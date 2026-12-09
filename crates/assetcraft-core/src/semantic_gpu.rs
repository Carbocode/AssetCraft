//! Pure-Rust GPU acceleration for local semantic embeddings via `burn 0.22.1` (`wgpu` + Vulkan
//! SPIR-V / Metal MSL + kernel fusion + autotune).
//!
//! Weights are parsed directly from the already-downloaded ONNX files via `rten-onnx` (zero
//! duplicate model downloads). Every GPU initialization and inference call is wrapped in
//! `std::panic::catch_unwind` with transparent automatic fallback to `RtenSemanticEngine` (CPU).

use crate::semantic::{
    ComputeDeviceInfo, ComputeDevicePreference, DEFAULT_EG2_SOFT_TOKENS, MAX_EG2_SOFT_TOKENS,
    RtenSemanticEngine, SemanticEngine, SemanticError, SemanticModelProfile, SemanticThresholds,
    eg2_build_image_patches_vec, l2_normalize, resize_rgb8_bilinear,
};
use burn::backend::wgpu::{WgpuDevice, wgpu};
use burn::backend::{Device as BackendDevice, DeviceId};
use burn::prelude::*;
use burn::tensor::activation::softmax;
use burn::tensor::{DType, TensorData};
use half::f16;
use rten_onnx::onnx::{self, DataType};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use tokenizers::Tokenizer;

#[derive(Debug, Clone)]
struct ProbedGpuCandidate {
    info: ComputeDeviceInfo,
    device_id: DeviceId,
}

static PROBED_GPUS: OnceLock<Vec<ProbedGpuCandidate>> = OnceLock::new();

fn cpu_device_info() -> ComputeDeviceInfo {
    ComputeDeviceInfo {
        is_gpu: false,
        label: "CPU (rten)".to_owned(),
        backend: "CPU".to_owned(),
        is_discrete: false,
        supports_f16: false,
        auto_recommended: true,
    }
}

fn is_software_adapter(name: &str, device_type: wgpu::DeviceType) -> bool {
    if device_type == wgpu::DeviceType::Cpu {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.contains("llvmpipe")
        || lower.contains("lavapipe")
        || lower.contains("swiftshader")
        || lower.contains("microsoft basic render")
        || lower.contains("software")
}

fn wgpu_backend_label(backend: wgpu::Backend) -> &'static str {
    match backend {
        wgpu::Backend::Vulkan => "Vulkan",
        wgpu::Backend::Metal => "Metal",
        wgpu::Backend::Dx12 => "DX12",
        wgpu::Backend::Gl => "OpenGL",
        wgpu::Backend::BrowserWebGpu => "WebGPU",
        wgpu::Backend::Noop => "Noop",
    }
}

/// Quick one-time micro-probe for non-macOS integrated GPUs so fast APUs (e.g. Radeon 780M/890M,
/// Intel Arc iGPU) are auto-enabled while tiny 2-CU display iGPUs (slower than CPU) stay on CPU
/// in `Auto` mode.
fn micro_probe_igpu_fast(device_id: DeviceId) -> bool {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let device = Device::from(WgpuDevice::from_id(device_id));
        let a = Tensor::<2>::ones([512, 512], (&device, DType::F32));
        let b = Tensor::<2>::ones([512, 512], (&device, DType::F32));
        // Warmup shader compilation
        let _ = a
            .clone()
            .matmul(b.clone())
            .into_data()
            .try_to_vec::<f32>()
            .ok()?;
        let t0 = Instant::now();
        for _ in 0..4 {
            let _ = a
                .clone()
                .matmul(b.clone())
                .into_data()
                .try_to_vec::<f32>()
                .ok()?;
        }
        let avg_ms = t0.elapsed().as_secs_f64() * 1000.0 / 4.0;
        Some(avg_ms < 4.0)
    }));
    matches!(res, Ok(Some(true)))
}

/// Execute a probe closure on an isolated OS thread so nested `futures_executor::block_on`
/// calls inside `wgpu` enumeration never panic when the caller is already inside `block_on`.
#[doc(hidden)]
pub fn run_probe_isolated<T, F>(f: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    std::thread::Builder::new()
        .name("assetcraft-gpu-probe".to_owned())
        .spawn(move || catch_unwind(AssertUnwindSafe(f)).ok())
        .ok()
        .and_then(|handle| handle.join().ok())
        .flatten()
}

fn probe_gpu_candidates() -> &'static [ProbedGpuCandidate] {
    PROBED_GPUS.get_or_init(|| {
        run_probe_isolated(|| {
            let instance =
                wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
            let backends = wgpu::Backends::VULKAN | wgpu::Backends::METAL | wgpu::Backends::DX12;
            let adapters = futures_executor::block_on(instance.enumerate_adapters(backends));

            let mut discrete_idx = 0u16;
            let mut integrated_idx = 0u16;
            let mut raw_candidates: Vec<(ProbedGpuCandidate, bool)> = Vec::new();
            let mut has_discrete = false;

            for adapter in adapters {
                let info = adapter.get_info();
                if is_software_adapter(&info.name, info.device_type) {
                    continue;
                }
                let (type_id, idx, is_discrete) = match info.device_type {
                    wgpu::DeviceType::DiscreteGpu => {
                        let i = discrete_idx;
                        discrete_idx = discrete_idx.saturating_add(1);
                        has_discrete = true;
                        (0u16, i, true)
                    }
                    wgpu::DeviceType::IntegratedGpu => {
                        let i = integrated_idx;
                        integrated_idx = integrated_idx.saturating_add(1);
                        (1u16, i, false)
                    }
                    _ => continue,
                };
                let supports_f16 = adapter.features().contains(wgpu::Features::SHADER_F16);
                let backend_str = wgpu_backend_label(info.backend).to_owned();
                let label = format!("{} ({})", info.name.trim(), backend_str);
                let device_id = DeviceId::new(type_id, idx);
                let needs_igpu_probe = !is_discrete && !cfg!(target_os = "macos");
                raw_candidates.push((
                    ProbedGpuCandidate {
                        info: ComputeDeviceInfo {
                            is_gpu: true,
                            label,
                            backend: backend_str,
                            is_discrete,
                            supports_f16,
                            auto_recommended: is_discrete || cfg!(target_os = "macos"),
                        },
                        device_id,
                    },
                    needs_igpu_probe,
                ));
            }

            let mut out = Vec::with_capacity(raw_candidates.len());
            for (mut cand, needs_igpu_probe) in raw_candidates {
                // Only spend ~15 ms micro-probing an iGPU when no discrete GPU is present.
                if needs_igpu_probe && !has_discrete {
                    cand.info.auto_recommended = micro_probe_igpu_fast(cand.device_id);
                }
                out.push(cand);
            }
            // Discrete GPUs first, then auto-recommended iGPUs, then remaining iGPUs.
            out.sort_by_key(|c| (!c.info.is_discrete, !c.info.auto_recommended));
            out
        })
        .unwrap_or_default()
    })
}

/// Probe hardware GPU compute devices available to Burn (`wgpu`).
/// Always includes the CPU (`rten`) fallback entry at the end.
pub fn probe_compute_devices() -> Vec<ComputeDeviceInfo> {
    let mut devices: Vec<ComputeDeviceInfo> = probe_gpu_candidates()
        .iter()
        .map(|c| c.info.clone())
        .collect();
    devices.push(cpu_device_info());
    devices
}

/// Return the device that `ComputeDevicePreference` will select on this machine.
pub fn select_compute_device(preference: ComputeDevicePreference) -> ComputeDeviceInfo {
    select_gpu_candidate(preference)
        .map(|c| c.info)
        .unwrap_or_else(cpu_device_info)
}

fn select_gpu_candidate(preference: ComputeDevicePreference) -> Option<ProbedGpuCandidate> {
    if preference == ComputeDevicePreference::CpuOnly {
        return None;
    }
    let candidates = probe_gpu_candidates();
    match preference {
        ComputeDevicePreference::CpuOnly => None,
        ComputeDevicePreference::Auto => {
            candidates.iter().find(|c| c.info.auto_recommended).cloned()
        }
        ComputeDevicePreference::Gpu => candidates.first().cloned(),
    }
}

// =========================================================================
// ONNX weight readers (zero duplicate downloads via `rten-onnx`)
// =========================================================================

struct SiglipOnnxStore {
    inits: HashMap<String, onnx::TensorProto>,
    node_weight_input: HashMap<String, String>,
}

fn read_u8_or_i8_as_f32(t: &onnx::TensorProto, dtype: DataType) -> Vec<f32> {
    if let Some(raw) = &t.raw_data {
        let b = raw.borrow();
        if dtype == DataType::INT8 {
            b.iter().map(|&v| v as i8 as f32).collect()
        } else {
            b.iter().map(|&v| v as f32).collect()
        }
    } else if !t.int32_data.is_empty() {
        t.int32_data.iter().map(|&v| v as f32).collect()
    } else {
        vec![0.0]
    }
}

impl SiglipOnnxStore {
    fn open(path: &Path) -> Result<Self, SemanticError> {
        let file = File::open(path)?;
        let model = onnx::ModelProto::parse_file(file)
            .map_err(|e| SemanticError::Engine(format!("failed to parse ONNX {path:?}: {e}")))?;
        let graph = model
            .graph
            .ok_or_else(|| SemanticError::Engine("ONNX model missing graph".to_owned()))?;
        let mut inits = HashMap::with_capacity(graph.initializer.len());
        for t in graph.initializer {
            if let Some(name) = t.name.clone() {
                inits.insert(name, t);
            }
        }
        let mut node_weight_input = HashMap::new();
        for n in graph.node {
            if matches!(n.op_type.as_deref(), Some("MatMulInteger" | "ConvInteger"))
                && let (Some(name), Some(w_in)) = (n.name, n.input.get(1))
            {
                node_weight_input.insert(name, w_in.clone());
            }
        }
        Ok(Self {
            inits,
            node_weight_input,
        })
    }

    fn init(&self, name: &str) -> Result<&onnx::TensorProto, SemanticError> {
        self.inits
            .get(name)
            .ok_or_else(|| SemanticError::Engine(format!("missing ONNX initializer {name}")))
    }

    fn f32_vec(&self, name: &str) -> Result<(Vec<f32>, Vec<usize>), SemanticError> {
        let t = self.init(name)?;
        let shape: Vec<usize> = t.dims.iter().map(|&d| d as usize).collect();
        let data = if !t.float_data.is_empty() {
            t.float_data.clone()
        } else if let Some(raw) = &t.raw_data {
            raw.borrow()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&c| f32::from_le_bytes(c))
                .collect()
        } else {
            return Err(SemanticError::Engine(format!("no f32 data for {name}")));
        };
        Ok((data, shape))
    }

    fn dequant_i8_or_u8(&self, q_name: &str) -> Result<(Vec<f32>, Vec<usize>), SemanticError> {
        let base = q_name.strip_suffix("_quantized").unwrap_or(q_name);
        let scale_name = format!("{base}_scale");
        let zp_name = format!("{base}_zero_point");
        let qt = self.init(q_name)?;
        let shape: Vec<usize> = qt.dims.iter().map(|&d| d as usize).collect();
        let (scales, _) = self.f32_vec(&scale_name)?;
        let zpt = self.init(&zp_name)?;
        let dtype = qt
            .data_type
            .ok_or_else(|| SemanticError::Engine(format!("missing dtype for {q_name}")))?;

        let q_vals = read_u8_or_i8_as_f32(qt, dtype);
        let zp_vals = read_u8_or_i8_as_f32(zpt, dtype);
        let numel: usize = shape.iter().product();
        if q_vals.len() < numel {
            return Err(SemanticError::Engine(format!(
                "short quantized tensor {q_name}: {} < {numel}",
                q_vals.len()
            )));
        }
        let mut out = vec![0.0f32; numel];
        if shape.len() == 4 {
            let out_c = shape[0];
            let stride = numel / out_c.max(1);
            for oc in 0..out_c {
                let sc = if scales.len() == 1 {
                    scales[0]
                } else {
                    scales[oc]
                };
                let zp = if zp_vals.len() == 1 {
                    zp_vals[0]
                } else {
                    zp_vals[oc]
                };
                for k in 0..stride {
                    let idx = oc * stride + k;
                    out[idx] = (q_vals[idx] - zp) * sc;
                }
            }
        } else if shape.len() == 2 {
            let rows = shape[0];
            let cols = shape[1];
            for r in 0..rows {
                for c in 0..cols {
                    let idx = r * cols + c;
                    let sc = if scales.len() == 1 {
                        scales[0]
                    } else {
                        scales[c]
                    };
                    let zp = if zp_vals.len() == 1 {
                        zp_vals[0]
                    } else {
                        zp_vals[c]
                    };
                    out[idx] = (q_vals[idx] - zp) * sc;
                }
            }
        } else {
            return Err(SemanticError::Engine(format!(
                "unexpected quantized tensor rank for {q_name}: {shape:?}"
            )));
        }
        Ok((out, shape))
    }

    fn matmul_raw_for_node(
        &self,
        node_name: &str,
    ) -> Result<(Vec<f32>, [usize; 2]), SemanticError> {
        let q_name = self.node_weight_input.get(node_name).ok_or_else(|| {
            SemanticError::Engine(format!("missing quantized MatMul node {node_name}"))
        })?;
        let (vals, shape) = self.dequant_i8_or_u8(q_name)?;
        if shape.len() != 2 {
            return Err(SemanticError::Engine(format!(
                "expected 2D MatMul weight for {node_name}, got {shape:?}"
            )));
        }
        Ok((vals, [shape[0], shape[1]]))
    }

    fn matmul_weight_for_node(
        &self,
        node_name: &str,
        device: &Device,
        dtype: DType,
    ) -> Result<Tensor<2>, SemanticError> {
        let (vals, shape) = self.matmul_raw_for_node(node_name)?;
        Ok(Tensor::<2>::from_data(
            TensorData::new(vals, shape),
            (device, dtype),
        ))
    }

    fn tensor_1d(
        &self,
        name: &str,
        device: &Device,
        dtype: DType,
    ) -> Result<Tensor<1>, SemanticError> {
        let (vals, shape) = self.f32_vec(name)?;
        Ok(Tensor::<1>::from_data(
            TensorData::new(vals, [shape[0]]),
            (device, dtype),
        ))
    }

    fn tensor_3d(
        &self,
        name: &str,
        device: &Device,
        dtype: DType,
    ) -> Result<Tensor<3>, SemanticError> {
        let (vals, shape) = self.f32_vec(name)?;
        Ok(Tensor::<3>::from_data(
            TensorData::new(vals, [shape[0], shape[1], shape[2]]),
            (device, dtype),
        ))
    }
}

fn open_contained_external_data(dir: &Path, loc: &str) -> Result<File, SemanticError> {
    if loc.is_empty() || loc.contains('\0') || loc.starts_with('/') || loc.starts_with('\\') {
        return Err(SemanticError::Engine(format!(
            "rejected invalid ONNX external_data location: {loc}"
        )));
    }
    let rel = Path::new(loc);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(SemanticError::Engine(format!(
            "rejected non-contained ONNX external_data location: {loc}"
        )));
    }
    for seg in loc.split(['/', '\\']) {
        let bytes = seg.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return Err(SemanticError::Engine(format!(
                "rejected drive-prefixed ONNX external_data location: {loc}"
            )));
        }
    }
    let canonical_dir = std::fs::canonicalize(dir)?;
    let candidate = dir.join(rel);
    let canonical_file = std::fs::canonicalize(&candidate)?;
    if !canonical_file.starts_with(&canonical_dir) {
        return Err(SemanticError::Engine(format!(
            "rejected ONNX external_data path escaping model bundle: {loc}"
        )));
    }
    let file = File::open(&canonical_file)?;
    if !file.metadata()?.is_file() {
        return Err(SemanticError::Engine(format!(
            "ONNX external_data target is not a regular file: {loc}"
        )));
    }
    Ok(file)
}

struct ExternalOnnxStore {
    dir: PathBuf,
    inits: HashMap<String, onnx::TensorProto>,
    nodes: Vec<onnx::NodeProto>,
    ext_files: HashMap<String, Vec<u8>>,
}

impl ExternalOnnxStore {
    fn open(path: &Path) -> Result<Self, SemanticError> {
        let dir = path
            .parent()
            .ok_or_else(|| SemanticError::Engine("ONNX path has no parent dir".to_owned()))?
            .to_path_buf();
        let file = File::open(path)?;
        let model = onnx::ModelProto::parse_file(file)
            .map_err(|e| SemanticError::Engine(format!("failed to parse ONNX {path:?}: {e}")))?;
        let graph = model
            .graph
            .ok_or_else(|| SemanticError::Engine("ONNX model missing graph".to_owned()))?;
        let mut inits = HashMap::with_capacity(graph.initializer.len());
        let mut ext_files = HashMap::new();
        for t in graph.initializer {
            if let Some(name) = t.name.clone() {
                for kv in &t.external_data {
                    if kv.key.as_deref() == Some("location")
                        && let Some(loc) = kv.value.as_ref()
                        && !ext_files.contains_key(loc)
                    {
                        let mut buf = Vec::new();
                        open_contained_external_data(&dir, loc)?.read_to_end(&mut buf)?;
                        ext_files.insert(loc.clone(), buf);
                    }
                }
                inits.insert(name, t);
            }
        }
        Ok(Self {
            dir,
            inits,
            nodes: graph.node,
            ext_files,
        })
    }

    fn init(&self, name: &str) -> Result<&onnx::TensorProto, SemanticError> {
        self.inits
            .get(name)
            .ok_or_else(|| SemanticError::Engine(format!("missing ONNX initializer {name}")))
    }

    fn read_raw_bytes(&self, t: &onnx::TensorProto) -> Result<Vec<u8>, SemanticError> {
        if let Some(raw) = &t.raw_data {
            return Ok(raw.borrow().clone());
        }
        let mut loc = None;
        let mut offset = 0usize;
        let mut length = 0usize;
        for kv in &t.external_data {
            match kv.key.as_deref() {
                Some("location") => loc = kv.value.clone(),
                Some("offset") => {
                    offset = kv.value.as_deref().unwrap_or("0").parse().map_err(|_| {
                        SemanticError::Engine("invalid external_data offset".to_owned())
                    })?;
                }
                Some("length") => {
                    length = kv.value.as_deref().unwrap_or("0").parse().map_err(|_| {
                        SemanticError::Engine("invalid external_data length".to_owned())
                    })?;
                }
                _ => {}
            }
        }
        let loc = loc.ok_or_else(|| {
            SemanticError::Engine(format!("missing external_data location for {:?}", t.name))
        })?;
        if let Some(buf) = self.ext_files.get(&loc) {
            let end = offset.saturating_add(length);
            if end <= buf.len() {
                return Ok(buf[offset..end].to_vec());
            }
            return Err(SemanticError::Engine(format!(
                "external_data range out of bounds for {:?}",
                t.name
            )));
        }
        let mut f = open_contained_external_data(&self.dir, &loc)?;
        f.seek(SeekFrom::Start(offset as u64))?;
        let mut out = vec![0u8; length];
        f.read_exact(&mut out)?;
        Ok(out)
    }

    fn f32_vec(&self, name: &str) -> Result<(Vec<f32>, Vec<usize>), SemanticError> {
        let t = self.init(name)?;
        let shape: Vec<usize> = t.dims.iter().map(|&d| d as usize).collect();
        if !t.float_data.is_empty() {
            return Ok((t.float_data.clone(), shape));
        }
        let bytes = self.read_raw_bytes(t)?;
        let vals = match t.data_type {
            Some(DataType::FLOAT) => bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&c| f32::from_le_bytes(c))
                .collect(),
            Some(DataType::FLOAT16) => bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| f16::from_le_bytes(c).to_f32())
                .collect(),
            dt => {
                return Err(SemanticError::Engine(format!(
                    "unsupported ONNX dtype {dt:?} for {name}"
                )));
            }
        };
        Ok((vals, shape))
    }

    fn f16_raw_bytes(&self, name: &str) -> Result<(Vec<u8>, Vec<usize>), SemanticError> {
        let t = self.init(name)?;
        if t.data_type != Some(DataType::FLOAT16) {
            return Err(SemanticError::Engine(format!(
                "expected FLOAT16 for {name}, got {:?}",
                t.data_type
            )));
        }
        let shape: Vec<usize> = t.dims.iter().map(|&d| d as usize).collect();
        Ok((self.read_raw_bytes(t)?, shape))
    }

    fn tensor_1d(
        &self,
        name: &str,
        device: &Device,
        dtype: DType,
    ) -> Result<Tensor<1>, SemanticError> {
        let (v, s) = self.f32_vec(name)?;
        Ok(Tensor::<1>::from_data(
            TensorData::new(v, [s[0]]),
            (device, dtype),
        ))
    }

    fn tensor_2d(
        &self,
        name: &str,
        device: &Device,
        dtype: DType,
    ) -> Result<Tensor<2>, SemanticError> {
        let (v, s) = self.f32_vec(name)?;
        Ok(Tensor::<2>::from_data(
            TensorData::new(v, [s[0], s[1]]),
            (device, dtype),
        ))
    }

    fn tensor_2d_transposed(
        &self,
        name: &str,
        device: &Device,
        dtype: DType,
    ) -> Result<Tensor<2>, SemanticError> {
        let (v, s) = self.f32_vec(name)?;
        let (rows, cols) = (s[0], s[1]);
        let mut out = vec![0.0f32; rows * cols];
        for r in 0..rows {
            for c in 0..cols {
                out[c * rows + r] = v[r * cols + c];
            }
        }
        Ok(Tensor::<2>::from_data(
            TensorData::new(out, [cols, rows]),
            (device, dtype),
        ))
    }
}

// =========================================================================
// Shared mixed-precision Burn tensor ops (F16 matmuls, F32 norms/activations)
// =========================================================================

fn layer_norm_3d(x: Tensor<3>, w: &Tensor<1>, b: &Tensor<1>, eps: f64) -> Tensor<3> {
    let dt = x.dtype();
    let xf = x.cast(DType::F32);
    let mean = xf.clone().mean_dim(2);
    let centered = xf - mean;
    let var = (centered.clone() * centered.clone()).mean_dim(2);
    let norm = (centered / (var + eps).sqrt()).cast(dt);
    let d = w.dims()[0];
    norm * w.clone().reshape([1, 1, d]) + b.clone().reshape([1, 1, d])
}

fn rms_norm_3d(x: Tensor<3>, w: &Tensor<1>, eps: f64) -> Tensor<3> {
    let d = w.dims()[0];
    let xf = x.cast(DType::F32);
    let rms = ((xf.clone() * xf.clone()).mean_dim(2) + eps).sqrt();
    (xf / rms).cast(w.dtype()) * w.clone().reshape([1, 1, d])
}

fn rms_norm_4d(x: Tensor<4>, w: &Tensor<1>, eps: f64) -> Tensor<4> {
    let d = w.dims()[0];
    let xf = x.cast(DType::F32);
    let rms = ((xf.clone() * xf.clone()).mean_dim(3) + eps).sqrt();
    (xf / rms).cast(w.dtype()) * w.clone().reshape([1, 1, 1, d])
}

fn rms_norm_4d_unweighted(x: Tensor<4>, eps: f64) -> Tensor<4> {
    let dt = x.dtype();
    let xf = x.cast(DType::F32);
    let rms = ((xf.clone() * xf.clone()).mean_dim(3) + eps).sqrt();
    (xf / rms).cast(dt)
}

fn gelu_tanh_3d(x: Tensor<3>) -> Tensor<3> {
    let dt = x.dtype();
    let xf = x.cast(DType::F32);
    let x2 = xf.clone() * xf.clone();
    let x3 = x2 * xf.clone();
    let inner = (xf.clone() + x3 * 0.044715f32) * 0.797_884_6f32;
    (xf * (inner.tanh() + 1.0) * 0.5).cast(dt)
}

fn matmul3(x: Tensor<3>, w: &Tensor<2>) -> Tensor<3> {
    let [bsz, seq, in_d] = x.dims();
    let [_, out_d] = w.dims();
    x.reshape([bsz * seq, in_d])
        .matmul(w.clone())
        .reshape([bsz, seq, out_d])
}

fn linear3(x: Tensor<3>, w: &Tensor<2>, b: &Tensor<1>) -> Tensor<3> {
    let [_, out_d] = w.dims();
    matmul3(x, w) + b.clone().reshape([1, 1, out_d])
}

fn tensor_to_f32_vec<const D: usize>(t: Tensor<D>) -> Result<Vec<f32>, SemanticError> {
    t.cast(DType::F32)
        .into_data()
        .try_to_vec::<f32>()
        .map_err(|e| SemanticError::Engine(format!("GPU readback failed: {e:?}")))
}

// =========================================================================
// SigLIP 2 Base on Burn GPU
// =========================================================================

struct SiglipLayer {
    ln1_w: Tensor<1>,
    ln1_b: Tensor<1>,
    qkv_w: Tensor<2>,
    qkv_b: Tensor<1>,
    out_w: Tensor<2>,
    out_b: Tensor<1>,
    ln2_w: Tensor<1>,
    ln2_b: Tensor<1>,
    fc1_w: Tensor<2>,
    fc1_b: Tensor<1>,
    fc2_w: Tensor<2>,
    fc2_b: Tensor<1>,
}

impl SiglipLayer {
    fn load(
        store: &SiglipOnnxStore,
        prefix_dot: &str,
        prefix_slash: &str,
        idx: usize,
        device: &Device,
        dtype: DType,
    ) -> Result<Self, SemanticError> {
        let p = format!("{prefix_dot}.encoder.layers.{idx}");
        let s = format!("/{prefix_slash}/encoder/layers.{idx}");
        let (qw, [d, _]) =
            store.matmul_raw_for_node(&format!("{s}/self_attn/q_proj/MatMul_quant"))?;
        let (kw, _) = store.matmul_raw_for_node(&format!("{s}/self_attn/k_proj/MatMul_quant"))?;
        let (vw, _) = store.matmul_raw_for_node(&format!("{s}/self_attn/v_proj/MatMul_quant"))?;
        let mut qkv = vec![0.0f32; d * 3 * d];
        for r in 0..d {
            qkv[r * 3 * d..r * 3 * d + d].copy_from_slice(&qw[r * d..(r + 1) * d]);
            qkv[r * 3 * d + d..r * 3 * d + 2 * d].copy_from_slice(&kw[r * d..(r + 1) * d]);
            qkv[r * 3 * d + 2 * d..r * 3 * d + 3 * d].copy_from_slice(&vw[r * d..(r + 1) * d]);
        }
        let mut qkv_b_vec = store.f32_vec(&format!("{p}.self_attn.q_proj.bias"))?.0;
        qkv_b_vec.extend(store.f32_vec(&format!("{p}.self_attn.k_proj.bias"))?.0);
        qkv_b_vec.extend(store.f32_vec(&format!("{p}.self_attn.v_proj.bias"))?.0);
        Ok(Self {
            ln1_w: store.tensor_1d(&format!("{p}.layer_norm1.weight"), device, dtype)?,
            ln1_b: store.tensor_1d(&format!("{p}.layer_norm1.bias"), device, dtype)?,
            qkv_w: Tensor::<2>::from_data(TensorData::new(qkv, [d, 3 * d]), (device, dtype)),
            qkv_b: Tensor::<1>::from_data(TensorData::new(qkv_b_vec, [3 * d]), (device, dtype)),
            out_w: store.matmul_weight_for_node(
                &format!("{s}/self_attn/out_proj/MatMul_quant"),
                device,
                dtype,
            )?,
            out_b: store.tensor_1d(&format!("{p}.self_attn.out_proj.bias"), device, dtype)?,
            ln2_w: store.tensor_1d(&format!("{p}.layer_norm2.weight"), device, dtype)?,
            ln2_b: store.tensor_1d(&format!("{p}.layer_norm2.bias"), device, dtype)?,
            fc1_w: store.matmul_weight_for_node(
                &format!("{s}/mlp/fc1/MatMul_quant"),
                device,
                dtype,
            )?,
            fc1_b: store.tensor_1d(&format!("{p}.mlp.fc1.bias"), device, dtype)?,
            fc2_w: store.matmul_weight_for_node(
                &format!("{s}/mlp/fc2/MatMul_quant"),
                device,
                dtype,
            )?,
            fc2_b: store.tensor_1d(&format!("{p}.mlp.fc2.bias"), device, dtype)?,
        })
    }

    fn forward(&self, x: Tensor<3>) -> Tensor<3> {
        let [bsz, seq, d] = x.dims();
        let heads = 12usize;
        let head_dim = d / heads;
        let dt = x.dtype();
        let h = layer_norm_3d(x.clone(), &self.ln1_w, &self.ln1_b, 1e-6);
        let qkv = linear3(h, &self.qkv_w, &self.qkv_b).reshape([bsz, seq, 3, heads, head_dim]);
        let q = qkv
            .clone()
            .slice([0..bsz, 0..seq, 0..1, 0..heads, 0..head_dim])
            .reshape([bsz, seq, heads, head_dim])
            .swap_dims(1, 2);
        let k = qkv
            .clone()
            .slice([0..bsz, 0..seq, 1..2, 0..heads, 0..head_dim])
            .reshape([bsz, seq, heads, head_dim])
            .swap_dims(1, 2);
        let v = qkv
            .slice([0..bsz, 0..seq, 2..3, 0..heads, 0..head_dim])
            .reshape([bsz, seq, heads, head_dim])
            .swap_dims(1, 2);
        let scale = (head_dim as f32).sqrt().recip();
        let attn = softmax(q.matmul(k.swap_dims(2, 3)).cast(DType::F32) * scale, 3).cast(dt);
        let ctx = attn.matmul(v).swap_dims(1, 2).reshape([bsz, seq, d]);
        let x = x + linear3(ctx, &self.out_w, &self.out_b);

        let h2 = layer_norm_3d(x.clone(), &self.ln2_w, &self.ln2_b, 1e-6);
        let mlp = linear3(
            gelu_tanh_3d(linear3(h2, &self.fc1_w, &self.fc1_b)),
            &self.fc2_w,
            &self.fc2_b,
        );
        x + mlp
    }
}

struct BurnSiglip2Vision {
    patch_w: Tensor<2>,
    patch_b: Tensor<1>,
    pos_emb: Tensor<3>,
    layers: Vec<SiglipLayer>,
    post_ln_w: Tensor<1>,
    post_ln_b: Tensor<1>,
    probe: Tensor<3>,
    head_q_w: Tensor<2>,
    head_q_b: Tensor<1>,
    head_kv_w: Tensor<2>,
    head_kv_b: Tensor<1>,
    head_out_w: Tensor<2>,
    head_out_b: Tensor<1>,
    head_ln_w: Tensor<1>,
    head_ln_b: Tensor<1>,
    head_fc1_w: Tensor<2>,
    head_fc1_b: Tensor<1>,
    head_fc2_w: Tensor<2>,
    head_fc2_b: Tensor<1>,
    device: Device,
    dtype: DType,
}

impl BurnSiglip2Vision {
    fn load(path: &Path, device: Device, dtype: DType) -> Result<Self, SemanticError> {
        let store = SiglipOnnxStore::open(path)?;
        let (pw_raw, pw_shape) =
            store.dequant_i8_or_u8("vision_model.embeddings.patch_embedding.weight_quantized")?;
        if pw_shape != [768, 3, 16, 16] {
            return Err(SemanticError::Engine(format!(
                "unexpected SigLIP 2 patch weight shape {pw_shape:?}"
            )));
        }
        let mut pw_t = vec![0.0f32; 768 * 768];
        for oc in 0..768 {
            for k in 0..768 {
                pw_t[k * 768 + oc] = pw_raw[oc * 768 + k];
            }
        }
        let mut layers = Vec::with_capacity(12);
        for i in 0..12 {
            layers.push(SiglipLayer::load(
                &store,
                "vision_model",
                "vision_model",
                i,
                &device,
                dtype,
            )?);
        }
        Ok(Self {
            patch_w: Tensor::<2>::from_data(TensorData::new(pw_t, [768, 768]), (&device, dtype)),
            patch_b: store.tensor_1d(
                "vision_model.embeddings.patch_embedding.bias",
                &device,
                dtype,
            )?,
            pos_emb: store.tensor_3d(
                "/vision_model/embeddings/position_embedding/Gather_output_0",
                &device,
                dtype,
            )?,
            layers,
            post_ln_w: store.tensor_1d("vision_model.post_layernorm.weight", &device, dtype)?,
            post_ln_b: store.tensor_1d("vision_model.post_layernorm.bias", &device, dtype)?,
            probe: store.tensor_3d("/vision_model/head/Expand_output_0", &device, dtype)?,
            head_q_w: store.matmul_weight_for_node(
                "/vision_model/head/attention/MatMul_quant",
                &device,
                dtype,
            )?,
            head_q_b: store.tensor_1d(
                "/vision_model/head/attention/Slice_3_output_0",
                &device,
                dtype,
            )?,
            head_kv_w: store.matmul_weight_for_node(
                "/vision_model/head/attention/MatMul_1_quant",
                &device,
                dtype,
            )?,
            head_kv_b: store.tensor_1d(
                "/vision_model/head/attention/Slice_4_output_0",
                &device,
                dtype,
            )?,
            head_out_w: store.matmul_weight_for_node(
                "/vision_model/head/attention/Gemm_MatMul_quant",
                &device,
                dtype,
            )?,
            head_out_b: store.tensor_1d(
                "vision_model.head.attention.out_proj.bias",
                &device,
                dtype,
            )?,
            head_ln_w: store.tensor_1d("vision_model.head.layernorm.weight", &device, dtype)?,
            head_ln_b: store.tensor_1d("vision_model.head.layernorm.bias", &device, dtype)?,
            head_fc1_w: store.matmul_weight_for_node(
                "/vision_model/head/mlp/fc1/MatMul_quant",
                &device,
                dtype,
            )?,
            head_fc1_b: store.tensor_1d("vision_model.head.mlp.fc1.bias", &device, dtype)?,
            head_fc2_w: store.matmul_weight_for_node(
                "/vision_model/head/mlp/fc2/MatMul_quant",
                &device,
                dtype,
            )?,
            head_fc2_b: store.tensor_1d("vision_model.head.mlp.fc2.bias", &device, dtype)?,
            device,
            dtype,
        })
    }

    fn forward_rgb8_batch(
        &self,
        frames: &[(&[u8], u32, u32)],
    ) -> Result<Vec<Vec<f32>>, SemanticError> {
        if frames.is_empty() {
            return Ok(Vec::new());
        }
        let bsz = frames.len();
        let mut patches_flat = Vec::with_capacity(bsz * 196 * 768);
        for &(rgb, width, height) in frames {
            let resized = resize_rgb8_bilinear(rgb, width, height, 224, 224);
            for py in 0..14usize {
                for px in 0..14usize {
                    for c in 0..3usize {
                        for dy in 0..16usize {
                            let y = py * 16 + dy;
                            for dx in 0..16usize {
                                let x = px * 16 + dx;
                                let src = (y * 224 + x) * 3 + c;
                                patches_flat.push((resized[src] as f32 / 255.0 - 0.5) * 2.0);
                            }
                        }
                    }
                }
            }
        }
        let x_in = Tensor::<3>::from_data(
            TensorData::new(patches_flat, [bsz, 196, 768]),
            (&self.device, self.dtype),
        );
        let mut x = linear3(x_in, &self.patch_w, &self.patch_b) + self.pos_emb.clone();
        for layer in &self.layers {
            x = layer.forward(x);
        }
        let hidden = layer_norm_3d(x, &self.post_ln_w, &self.post_ln_b, 1e-6);

        let probe = self.probe.clone().repeat_dim(0, bsz);
        let q = linear3(probe, &self.head_q_w, &self.head_q_b)
            .reshape([bsz, 1, 12, 64])
            .swap_dims(1, 2);
        let kv = linear3(hidden, &self.head_kv_w, &self.head_kv_b);
        let k = kv
            .clone()
            .slice([0..bsz, 0..196, 0..768])
            .reshape([bsz, 196, 12, 64])
            .swap_dims(1, 2);
        let v = kv
            .slice([0..bsz, 0..196, 768..1536])
            .reshape([bsz, 196, 12, 64])
            .swap_dims(1, 2);
        let attn = softmax(
            q.matmul(k.swap_dims(2, 3)).cast(DType::F32) * (64.0f32.sqrt().recip()),
            3,
        )
        .cast(self.dtype);
        let ctx = attn.matmul(v).swap_dims(1, 2).reshape([bsz, 1, 768]);
        let h = linear3(ctx, &self.head_out_w, &self.head_out_b);
        let h_ln = layer_norm_3d(h.clone(), &self.head_ln_w, &self.head_ln_b, 1e-6);
        let out = h + linear3(
            gelu_tanh_3d(linear3(h_ln, &self.head_fc1_w, &self.head_fc1_b)),
            &self.head_fc2_w,
            &self.head_fc2_b,
        );
        let out_f32 = tensor_to_f32_vec(out)?;
        Ok(out_f32
            .as_chunks::<768>()
            .0
            .iter()
            .map(|c| {
                let mut v = c.to_vec();
                l2_normalize(&mut v);
                v
            })
            .collect())
    }
}

struct BurnSiglip2Text {
    tok_q: Vec<u8>,
    tok_scale: f32,
    tok_zp: f32,
    pos_emb: Tensor<3>,
    layers: Vec<SiglipLayer>,
    final_ln_w: Tensor<1>,
    final_ln_b: Tensor<1>,
    head_w: Tensor<2>,
    head_b: Tensor<1>,
    device: Device,
    dtype: DType,
}

impl BurnSiglip2Text {
    fn load(path: &Path, device: Device, dtype: DType) -> Result<Self, SemanticError> {
        let store = SiglipOnnxStore::open(path)?;
        let tok_q = store
            .init("text_model.embeddings.token_embedding.weight_quantized")?
            .raw_data
            .as_ref()
            .ok_or_else(|| {
                SemanticError::Engine("missing SigLIP 2 token_embedding raw_data".to_owned())
            })?
            .borrow()
            .clone();
        let (tok_sc, _) = store.f32_vec("text_model.embeddings.token_embedding.weight_scale")?;
        let tok_zp = read_u8_or_i8_as_f32(
            store.init("text_model.embeddings.token_embedding.weight_zero_point")?,
            DataType::UINT8,
        )[0];
        let (pos_vals, _) =
            store.dequant_i8_or_u8("text_model.embeddings.position_embedding.weight_quantized")?;
        let mut layers = Vec::with_capacity(12);
        for i in 0..12 {
            layers.push(SiglipLayer::load(
                &store,
                "text_model",
                "text_model",
                i,
                &device,
                dtype,
            )?);
        }
        Ok(Self {
            tok_q,
            tok_scale: tok_sc[0],
            tok_zp,
            pos_emb: Tensor::<3>::from_data(
                TensorData::new(pos_vals, [1, 64, 768]),
                (&device, dtype),
            ),
            layers,
            final_ln_w: store.tensor_1d("text_model.final_layer_norm.weight", &device, dtype)?,
            final_ln_b: store.tensor_1d("text_model.final_layer_norm.bias", &device, dtype)?,
            head_w: store.matmul_weight_for_node(
                "/text_model/head/Gemm_MatMul_quant",
                &device,
                dtype,
            )?,
            head_b: store.tensor_1d("text_model.head.bias", &device, dtype)?,
            device,
            dtype,
        })
    }

    fn forward_batch(&self, ids_batch: &[Vec<i32>]) -> Result<Vec<Vec<f32>>, SemanticError> {
        if ids_batch.is_empty() {
            return Ok(Vec::new());
        }
        let bsz = ids_batch.len();
        let vocab_rows = self.tok_q.len() / 768;
        let mut emb = vec![0.0f32; bsz * 64 * 768];
        for (b, ids) in ids_batch.iter().enumerate() {
            for (t, &id) in ids.iter().take(64).enumerate() {
                let row_idx = (id.max(0) as usize).min(vocab_rows.saturating_sub(1));
                let row = row_idx * 768;
                let dst = (b * 64 + t) * 768;
                for d in 0..768 {
                    emb[dst + d] = (self.tok_q[row + d] as f32 - self.tok_zp) * self.tok_scale;
                }
            }
        }
        let mut x = Tensor::<3>::from_data(
            TensorData::new(emb, [bsz, 64, 768]),
            (&self.device, self.dtype),
        ) + self.pos_emb.clone();
        for layer in &self.layers {
            x = layer.forward(x);
        }
        let h = layer_norm_3d(x, &self.final_ln_w, &self.final_ln_b, 1e-6);
        let last = h.slice([0..bsz, 63..64, 0..768]);
        let out = linear3(last, &self.head_w, &self.head_b);
        let out_f32 = tensor_to_f32_vec(out)?;
        Ok(out_f32
            .as_chunks::<768>()
            .0
            .iter()
            .map(|c| {
                let mut v = c.to_vec();
                l2_normalize(&mut v);
                v
            })
            .collect())
    }
}

// =========================================================================
// EmbeddingGemma 2 Vision + Gemma 4 Backbone on Burn GPU
// =========================================================================

struct Eg2VisionLayer {
    in_ln_w: Tensor<1>,
    qkv_w: Tensor<2>,
    q_norm_w: Tensor<1>,
    k_norm_w: Tensor<1>,
    o_w: Tensor<2>,
    post_attn_ln_w: Tensor<1>,
    pre_ff_ln_w: Tensor<1>,
    gate_up_w: Tensor<2>,
    down_w: Tensor<2>,
    post_ff_ln_w: Tensor<1>,
}

struct BurnEg2Vision {
    patch_w: Tensor<2>,
    pos_x_f16: Vec<u8>,
    pos_y_f16: Vec<u8>,
    rope_inv_freq: Vec<f32>,
    layers: Vec<Eg2VisionLayer>,
    final_norm_w: Tensor<1>,
    proj_w: Tensor<2>,
    device: Device,
    dtype: DType,
}

impl BurnEg2Vision {
    fn load(path: &Path, device: Device, dtype: DType) -> Result<Self, SemanticError> {
        let store = ExternalOnnxStore::open(path)?;
        let patch_w = store.tensor_2d("val_11", &device, dtype)?;
        let (pos_x_f16, _) = store.f16_raw_bytes("select_1")?;
        let (pos_y_f16, _) = store.f16_raw_bytes("select_3")?;
        let (rope_inv_freq, _) = store.f32_vec("_to_copy_1")?;

        let mut linear_weights: Vec<String> = Vec::new();
        let mut rms_weights: Vec<String> = Vec::new();
        for n in &store.nodes {
            let nm = n.name.as_deref().unwrap_or("");
            if nm.starts_with("node_linear_") && n.op_type.as_deref() == Some("MatMul") {
                linear_weights.push(n.input[1].clone());
            } else if n.op_type.as_deref() == Some("SimplifiedLayerNormalization") {
                rms_weights.push(n.input[1].clone());
            }
        }
        if linear_weights.len() != 112 || rms_weights.len() != 113 {
            return Err(SemanticError::Engine(format!(
                "unexpected EG2 vision graph layout: {} MatMuls, {} RMSNorms",
                linear_weights.len(),
                rms_weights.len()
            )));
        }

        let mut layers = Vec::with_capacity(16);
        for i in 0..16 {
            let lw = &linear_weights[i * 7..(i + 1) * 7];
            let rw = &rms_weights[i * 7..(i + 1) * 7];
            let (qw, _) = store.f32_vec(&lw[0])?;
            let (kw, _) = store.f32_vec(&lw[1])?;
            let (vw, _) = store.f32_vec(&lw[2])?;
            let mut qkv = vec![0.0f32; 768 * 2304];
            for r in 0..768 {
                qkv[r * 2304..r * 2304 + 768].copy_from_slice(&qw[r * 768..(r + 1) * 768]);
                qkv[r * 2304 + 768..r * 2304 + 1536].copy_from_slice(&kw[r * 768..(r + 1) * 768]);
                qkv[r * 2304 + 1536..r * 2304 + 2304].copy_from_slice(&vw[r * 768..(r + 1) * 768]);
            }
            let (gw, _) = store.f32_vec(&lw[4])?;
            let (uw, _) = store.f32_vec(&lw[5])?;
            let mut gu = vec![0.0f32; 768 * 6144];
            for r in 0..768 {
                gu[r * 6144..r * 6144 + 3072].copy_from_slice(&gw[r * 3072..(r + 1) * 3072]);
                gu[r * 6144 + 3072..r * 6144 + 6144].copy_from_slice(&uw[r * 3072..(r + 1) * 3072]);
            }
            layers.push(Eg2VisionLayer {
                in_ln_w: store.tensor_1d(&rw[0], &device, dtype)?,
                qkv_w: Tensor::<2>::from_data(TensorData::new(qkv, [768, 2304]), (&device, dtype)),
                q_norm_w: store.tensor_1d(&rw[1], &device, dtype)?,
                k_norm_w: store.tensor_1d(&rw[2], &device, dtype)?,
                o_w: store.tensor_2d(&lw[3], &device, dtype)?,
                post_attn_ln_w: store.tensor_1d(&rw[4], &device, dtype)?,
                pre_ff_ln_w: store.tensor_1d(&rw[5], &device, dtype)?,
                gate_up_w: Tensor::<2>::from_data(
                    TensorData::new(gu, [768, 6144]),
                    (&device, dtype),
                ),
                down_w: store.tensor_2d(&lw[6], &device, dtype)?,
                post_ff_ln_w: store.tensor_1d(&rw[6], &device, dtype)?,
            });
        }
        let final_norm_w = store.tensor_1d(&rms_weights[112], &device, dtype)?;
        let proj_w = store.tensor_2d_transposed(
            "embed_vision.embedding_projection.weight",
            &device,
            dtype,
        )?;
        Ok(Self {
            patch_w,
            pos_x_f16,
            pos_y_f16,
            rope_inv_freq,
            layers,
            final_norm_w,
            proj_w,
            device,
            dtype,
        })
    }

    fn apply_2d_rope(x: Tensor<4>, cos: &Tensor<4>, sin: &Tensor<4>) -> Tensor<4> {
        let [b, s, h, _] = x.dims();
        let x0 = x.clone().slice([0..b, 0..s, 0..h, 0..16]);
        let x1 = x.clone().slice([0..b, 0..s, 0..h, 16..32]);
        let y0 = x.clone().slice([0..b, 0..s, 0..h, 32..48]);
        let y1 = x.clone().slice([0..b, 0..s, 0..h, 48..64]);
        let swapped = Tensor::cat(vec![x1, x0, y1, y0], 3);
        x * cos.clone() + swapped * sin.clone()
    }

    fn forward_same_grid_batch(
        &self,
        pixels_flat: Vec<f32>,
        pos_ids: &[i32],
        bsz: usize,
        pw: usize,
        ph: usize,
    ) -> Tensor<3> {
        let num_patches = pw * ph;
        let max_pos = (self.pos_x_f16.len() / (768 * 2)).saturating_sub(1);
        let mut pos_emb = vec![0.0f32; bsz * num_patches * 768];
        let mut cos_v = vec![0.0f32; bsz * num_patches * 64];
        let mut sin_v = vec![0.0f32; bsz * num_patches * 64];
        for b in 0..bsz {
            for p in 0..num_patches {
                let px = (pos_ids[(b * num_patches + p) * 2].max(0) as usize).min(max_pos);
                let py = (pos_ids[(b * num_patches + p) * 2 + 1].max(0) as usize).min(max_pos);
                let dst = (b * num_patches + p) * 768;
                let ox = px * 768 * 2;
                let oy = py * 768 * 2;
                for d in 0..768 {
                    let vx = f16::from_le_bytes([
                        self.pos_x_f16[ox + d * 2],
                        self.pos_x_f16[ox + d * 2 + 1],
                    ])
                    .to_f32();
                    let vy = f16::from_le_bytes([
                        self.pos_y_f16[oy + d * 2],
                        self.pos_y_f16[oy + d * 2 + 1],
                    ])
                    .to_f32();
                    pos_emb[dst + d] = vx + vy;
                }
                let rdst = (b * num_patches + p) * 64;
                for k in 0..16 {
                    let ax = (px as f32) * self.rope_inv_freq[k];
                    let ay = (py as f32) * self.rope_inv_freq[k];
                    let (sx, cx) = ax.sin_cos();
                    let (sy, cy) = ay.sin_cos();
                    cos_v[rdst + k] = cx;
                    cos_v[rdst + 16 + k] = cx;
                    cos_v[rdst + 32 + k] = cy;
                    cos_v[rdst + 48 + k] = cy;
                    sin_v[rdst + k] = -sx;
                    sin_v[rdst + 16 + k] = sx;
                    sin_v[rdst + 32 + k] = -sy;
                    sin_v[rdst + 48 + k] = sy;
                }
            }
        }
        let cos = Tensor::<4>::from_data(
            TensorData::new(cos_v, [bsz, num_patches, 1, 64]),
            (&self.device, self.dtype),
        );
        let sin = Tensor::<4>::from_data(
            TensorData::new(sin_v, [bsz, num_patches, 1, 64]),
            (&self.device, self.dtype),
        );

        let x_in = Tensor::<3>::from_data(
            TensorData::new(pixels_flat, [bsz, num_patches, 768]),
            (&self.device, self.dtype),
        );
        let x_norm = (x_in - 0.5) * 2.0;
        let pos_t = Tensor::<3>::from_data(
            TensorData::new(pos_emb, [bsz, num_patches, 768]),
            (&self.device, self.dtype),
        );
        let mut x = matmul3(x_norm, &self.patch_w) + pos_t;

        for layer in &self.layers {
            let h = rms_norm_3d(x.clone(), &layer.in_ln_w, 1e-6);
            let qkv = matmul3(h, &layer.qkv_w).reshape([bsz, num_patches, 3, 12, 64]);
            let q = qkv
                .clone()
                .slice([0..bsz, 0..num_patches, 0..1, 0..12, 0..64])
                .reshape([bsz, num_patches, 12, 64]);
            let k = qkv
                .clone()
                .slice([0..bsz, 0..num_patches, 1..2, 0..12, 0..64])
                .reshape([bsz, num_patches, 12, 64]);
            let v = qkv
                .slice([0..bsz, 0..num_patches, 2..3, 0..12, 0..64])
                .reshape([bsz, num_patches, 12, 64]);

            let q = Self::apply_2d_rope(rms_norm_4d(q, &layer.q_norm_w, 1e-6), &cos, &sin)
                .swap_dims(1, 2);
            let k = Self::apply_2d_rope(rms_norm_4d(k, &layer.k_norm_w, 1e-6), &cos, &sin)
                .swap_dims(1, 2);
            let v = rms_norm_4d_unweighted(v, 1e-6).swap_dims(1, 2);

            let scores = q.matmul(k.swap_dims(2, 3));
            let attn = softmax(scores.cast(DType::F32), 3).cast(self.dtype);
            let ctx = attn
                .matmul(v)
                .swap_dims(1, 2)
                .reshape([bsz, num_patches, 768]);
            let sa_out = rms_norm_3d(matmul3(ctx, &layer.o_w), &layer.post_attn_ln_w, 1e-6);
            x = x + sa_out;

            let h2 = rms_norm_3d(x.clone(), &layer.pre_ff_ln_w, 1e-6);
            let gu = matmul3(h2, &layer.gate_up_w);
            let gate = gu.clone().slice([0..bsz, 0..num_patches, 0..3072]);
            let up = gu.slice([0..bsz, 0..num_patches, 3072..6144]);
            let ff = rms_norm_3d(
                matmul3(gelu_tanh_3d(gate) * up, &layer.down_w),
                &layer.post_ff_ln_w,
                1e-6,
            );
            x = x + ff;
        }

        let sh = ph / 3;
        let sw = pw / 3;
        let pooled = x
            .cast(DType::F32)
            .reshape([bsz, sh, 3, sw, 3, 768])
            .swap_dims(2, 3)
            .reshape([bsz, sh * sw, 9, 768])
            .mean_dim(2)
            .reshape([bsz, sh * sw, 768])
            * 27.712_812f32;
        let normed = rms_norm_3d(pooled.cast(self.dtype), &self.final_norm_w, 1e-6);
        matmul3(normed, &self.proj_w)
    }
}

struct Eg2BackboneLayer {
    is_full: bool,
    in_ln_w: Tensor<1>,
    in_ln_eps: f64,
    qkv_w: Tensor<2>,
    qkv_norm_w: Tensor<1>,
    o_w: Tensor<2>,
    post_attn_ln_w: Tensor<1>,
    pre_ff_ln_w: Tensor<1>,
    gate_up_w: Tensor<2>,
    down_w: Tensor<2>,
    post_ff_ln_w: Tensor<1>,
    ple_gate_w: Tensor<2>,
    ple_proj_w: Tensor<2>,
    ple_norm_w: Tensor<1>,
    layer_scalar: Option<f32>,
}

struct BurnEg2Backbone {
    embed_tokens_f16: Vec<u8>,
    full_inv_freq: Vec<f32>,
    slid_inv_freq: Vec<f32>,
    ple_model_proj_w: Tensor<2>,
    ple_proj_norm_w: Tensor<1>,
    ple_proj_norm_eps: f64,
    layers: Vec<Eg2BackboneLayer>,
    final_norm_w: Tensor<1>,
    final_norm_eps: f64,
    emb_proj_w: Tensor<2>,
    device: Device,
    dtype: DType,
}

impl BurnEg2Backbone {
    fn load(path: &Path, device: Device, dtype: DType) -> Result<Self, SemanticError> {
        let store = ExternalOnnxStore::open(path)?;
        let (embed_tokens_f16, _) = store.f16_raw_bytes("model.embed_tokens.weight")?;
        let (full_inv_freq, _) = store.f32_vec("model.rotary_emb.full_attention_inv_freq")?;
        let (slid_inv_freq, _) = store.f32_vec("model.rotary_emb.sliding_attention_inv_freq")?;
        let ple_model_proj_w = store.tensor_2d(
            "model.ple.per_layer_model_projection.MatMul.weight",
            &device,
            dtype,
        )?;
        let ple_proj_norm_w =
            store.tensor_1d("model.ple.per_layer_projection_norm.weight", &device, dtype)?;

        let find_eps = |node_name: &str| -> f64 {
            store
                .nodes
                .iter()
                .find(|n| n.name.as_deref() == Some(node_name))
                .and_then(|n| {
                    n.attribute
                        .iter()
                        .find(|a| a.name.as_deref() == Some("epsilon"))
                        .and_then(|a| a.f)
                })
                .unwrap_or(1e-6) as f64
        };
        let ple_proj_norm_eps =
            find_eps("/model/ple/per_layer_projection_norm/SimplifiedLayerNormalization");
        let final_norm_eps = find_eps("/model/norm/SkipSimplifiedLayerNormalization");

        let mut layers = Vec::with_capacity(24);
        for i in 0..24 {
            let is_full = matches!(i, 5 | 11 | 17 | 23);
            let in_ln_eps = if i == 0 {
                find_eps("/model/layers.0/input_layernorm/SimplifiedLayerNormalization")
            } else {
                find_eps(&format!(
                    "/model/layers.{i}/input_layernorm/SkipSimplifiedLayerNormalization"
                ))
            };
            let scalar_name = format!("model.layers.{i}.layer_scalar");
            let layer_scalar = if store.inits.contains_key(&scalar_name) {
                Some(store.f32_vec(&scalar_name)?.0[0])
            } else {
                None
            };
            layers.push(Eg2BackboneLayer {
                is_full,
                in_ln_w: store.tensor_1d(
                    &format!("model.layers.{i}.input_layernorm.weight"),
                    &device,
                    dtype,
                )?,
                in_ln_eps,
                qkv_w: store.tensor_2d(
                    &format!("model.layers.{i}.attn.qkv_proj.MatMul.weight"),
                    &device,
                    dtype,
                )?,
                qkv_norm_w: store.tensor_1d(
                    &format!("model.layers.{i}.attn.qkv_norm.weight"),
                    &device,
                    dtype,
                )?,
                o_w: store.tensor_2d(
                    &format!("model.layers.{i}.attn.o_proj.MatMul.weight"),
                    &device,
                    dtype,
                )?,
                post_attn_ln_w: store.tensor_1d(
                    &format!("model.layers.{i}.post_attention_layernorm.weight"),
                    &device,
                    dtype,
                )?,
                pre_ff_ln_w: store.tensor_1d(
                    &format!("model.layers.{i}.pre_feedforward_layernorm.weight"),
                    &device,
                    dtype,
                )?,
                gate_up_w: store.tensor_2d(
                    &format!("model.layers.{i}.mlp.gate_up_proj.MatMul.weight"),
                    &device,
                    dtype,
                )?,
                down_w: store.tensor_2d(
                    &format!("model.layers.{i}.mlp.down_proj.MatMul.weight"),
                    &device,
                    dtype,
                )?,
                post_ff_ln_w: store.tensor_1d(
                    &format!("model.layers.{i}.post_feedforward_layernorm.weight"),
                    &device,
                    dtype,
                )?,
                ple_gate_w: store.tensor_2d(
                    &format!("model.layers.{i}.ple.per_layer_input_gate.MatMul.weight"),
                    &device,
                    dtype,
                )?,
                ple_proj_w: store.tensor_2d(
                    &format!("model.layers.{i}.ple.per_layer_projection.MatMul.weight"),
                    &device,
                    dtype,
                )?,
                ple_norm_w: store.tensor_1d(
                    &format!("model.layers.{i}.ple.post_per_layer_input_norm.weight"),
                    &device,
                    dtype,
                )?,
                layer_scalar,
            });
        }
        let final_norm_w = store.tensor_1d("model.norm.weight", &device, dtype)?;
        let emb_proj_w =
            store.tensor_2d("model.embedding_projection.MatMul.weight", &device, dtype)?;
        Ok(Self {
            embed_tokens_f16,
            full_inv_freq,
            slid_inv_freq,
            ple_model_proj_w,
            ple_proj_norm_w,
            ple_proj_norm_eps,
            layers,
            final_norm_w,
            final_norm_eps,
            emb_proj_w,
            device,
            dtype,
        })
    }

    fn build_rope(&self, seq: usize, inv_freq: &[f32]) -> (Tensor<4>, Tensor<4>) {
        let half = inv_freq.len();
        let mut cos = vec![0.0f32; seq * half];
        let mut sin = vec![0.0f32; seq * half];
        for t in 0..seq {
            for k in 0..half {
                let a = (t as f32) * inv_freq[k];
                let (s, c) = a.sin_cos();
                cos[t * half + k] = c;
                sin[t * half + k] = s;
            }
        }
        (
            Tensor::<4>::from_data(
                TensorData::new(cos, [1, seq, 1, half]),
                (&self.device, self.dtype),
            ),
            Tensor::<4>::from_data(
                TensorData::new(sin, [1, seq, 1, half]),
                (&self.device, self.dtype),
            ),
        )
    }

    fn apply_rope_1d(x: Tensor<4>, cos: &Tensor<4>, sin: &Tensor<4>) -> Tensor<4> {
        let [b, s, h, d] = x.dims();
        let half = d / 2;
        let x1 = x.clone().slice([0..b, 0..s, 0..h, 0..half]);
        let x2 = x.slice([0..b, 0..s, 0..h, half..d]);
        let o1 = x1.clone() * cos.clone() - x2.clone() * sin.clone();
        let o2 = x2 * cos.clone() + x1 * sin.clone();
        Tensor::cat(vec![o1, o2], 3)
    }

    fn embed_tokens_batch(&self, ids_batch: &[Vec<i32>]) -> Tensor<3> {
        let bsz = ids_batch.len();
        let seq = ids_batch[0].len();
        let vocab_rows = self.embed_tokens_f16.len() / (512 * 2);
        let mut emb = vec![0.0f32; bsz * seq * 512];
        for (b, ids) in ids_batch.iter().enumerate() {
            for (t, &id) in ids.iter().enumerate() {
                let row = (id.max(0) as usize).min(vocab_rows.saturating_sub(1));
                let off = row * 512 * 2;
                let dst = (b * seq + t) * 512;
                for d in 0..512 {
                    emb[dst + d] = f16::from_le_bytes([
                        self.embed_tokens_f16[off + d * 2],
                        self.embed_tokens_f16[off + d * 2 + 1],
                    ])
                    .to_f32();
                }
            }
        }
        Tensor::<3>::from_data(
            TensorData::new(emb, [bsz, seq, 512]),
            (&self.device, self.dtype),
        )
    }

    fn forward_embeds(
        &self,
        embeds: Tensor<3>,
        valid_lens: &[usize],
    ) -> Result<Vec<Vec<f32>>, SemanticError> {
        let [bsz, seq, _] = embeds.dims();
        let (slid_cos, slid_sin) = self.build_rope(seq, &self.slid_inv_freq);
        let (full_cos, full_sin) = self.build_rope(seq, &self.full_inv_freq);

        let has_pad = valid_lens.iter().any(|&l| l < seq);
        let full_bias: Option<Tensor<4>> = if has_pad {
            let mut m = vec![0.0f32; bsz * seq];
            for (b, &vl) in valid_lens.iter().enumerate() {
                for j in vl..seq {
                    m[b * seq + j] = -65504.0;
                }
            }
            Some(Tensor::<4>::from_data(
                TensorData::new(m, [bsz, 1, 1, seq]),
                (&self.device, DType::F32),
            ))
        } else {
            None
        };
        let slid_bias: Option<Tensor<4>> = if has_pad || seq > 512 {
            let mut m = vec![0.0f32; bsz * seq * seq];
            for (b, &vl) in valid_lens.iter().enumerate() {
                for i in 0..seq {
                    for j in 0..seq {
                        if j >= vl || i.abs_diff(j) > 512 {
                            m[(b * seq + i) * seq + j] = -65504.0;
                        }
                    }
                }
            }
            Some(Tensor::<4>::from_data(
                TensorData::new(m, [bsz, 1, seq, seq]),
                (&self.device, DType::F32),
            ))
        } else {
            None
        };

        let ple_all = rms_norm_4d(
            matmul3(embeds.clone(), &self.ple_model_proj_w).reshape([bsz, seq, 24, 512]),
            &self.ple_proj_norm_w,
            self.ple_proj_norm_eps,
        );

        let mut h_in = rms_norm_3d(
            embeds.clone(),
            &self.layers[0].in_ln_w,
            self.layers[0].in_ln_eps,
        );
        let mut residual = embeds;
        let mut last_sum: Option<Tensor<3>> = None;

        for (i, layer) in self.layers.iter().enumerate() {
            let (head_dim, n_kv, q_dim, kv_dim, total_dim) = if layer.is_full {
                (512usize, 1usize, 2048usize, 512usize, 3072usize)
            } else {
                (256usize, 2usize, 1024usize, 512usize, 2048usize)
            };
            let n_chunks = total_dim / head_dim;
            let qkv_raw = matmul3(h_in, &layer.qkv_w);
            let qkv_normed =
                rms_norm_4d_unweighted(qkv_raw.reshape([bsz, seq, n_chunks, head_dim]), 1e-6)
                    .reshape([bsz, seq, total_dim])
                    * layer.qkv_norm_w.clone().reshape([1, 1, total_dim]);

            let q = qkv_normed
                .clone()
                .slice([0..bsz, 0..seq, 0..q_dim])
                .reshape([bsz, seq, 4, head_dim]);
            let k = qkv_normed
                .clone()
                .slice([0..bsz, 0..seq, q_dim..q_dim + kv_dim])
                .reshape([bsz, seq, n_kv, head_dim]);
            let v = qkv_normed
                .slice([0..bsz, 0..seq, q_dim + kv_dim..total_dim])
                .reshape([bsz, seq, n_kv, head_dim]);

            let (cos, sin) = if layer.is_full {
                (&full_cos, &full_sin)
            } else {
                (&slid_cos, &slid_sin)
            };
            let q = Self::apply_rope_1d(q, cos, sin).swap_dims(1, 2);
            let k = Self::apply_rope_1d(k, cos, sin).swap_dims(1, 2);
            let v = v.swap_dims(1, 2);

            let (k_exp, v_exp) = if n_kv == 1 {
                (k.repeat_dim(1, 4), v.repeat_dim(1, 4))
            } else {
                let k0 = k.clone().slice([0..bsz, 0..1, 0..seq, 0..head_dim]);
                let k1 = k.slice([0..bsz, 1..2, 0..seq, 0..head_dim]);
                let v0 = v.clone().slice([0..bsz, 0..1, 0..seq, 0..head_dim]);
                let v1 = v.slice([0..bsz, 1..2, 0..seq, 0..head_dim]);
                (
                    Tensor::cat(vec![k0.clone(), k0, k1.clone(), k1], 1),
                    Tensor::cat(vec![v0.clone(), v0, v1.clone(), v1], 1),
                )
            };

            let mut scores = q.matmul(k_exp.swap_dims(2, 3)).cast(DType::F32);
            let bias = if layer.is_full {
                &full_bias
            } else {
                &slid_bias
            };
            if let Some(b) = bias {
                scores = scores + b.clone();
            }
            let attn = softmax(scores, 3).cast(self.dtype);
            let ctx = attn
                .matmul(v_exp)
                .swap_dims(1, 2)
                .reshape([bsz, seq, q_dim]);
            let attn_out = rms_norm_3d(matmul3(ctx, &layer.o_w), &layer.post_attn_ln_w, 1e-6);

            let after_attn = residual + attn_out;
            let ff_in = rms_norm_3d(after_attn.clone(), &layer.pre_ff_ln_w, 1e-6);
            let gu = matmul3(ff_in, &layer.gate_up_w);
            let gate = gu.clone().slice([0..bsz, 0..seq, 0..2048]);
            let up = gu.slice([0..bsz, 0..seq, 2048..4096]);
            let ff_out = rms_norm_3d(
                matmul3(gelu_tanh_3d(gate) * up, &layer.down_w),
                &layer.post_ff_ln_w,
                1e-6,
            );
            let add_mlp = after_attn + ff_out;

            let ple_i = ple_all
                .clone()
                .slice([0..bsz, 0..seq, i..i + 1, 0..512])
                .reshape([bsz, seq, 512]);
            let ple_gated = gelu_tanh_3d(matmul3(add_mlp.clone(), &layer.ple_gate_w)) * ple_i;
            let ple_out = rms_norm_3d(
                matmul3(ple_gated, &layer.ple_proj_w),
                &layer.ple_norm_w,
                1e-6,
            );
            let sum = add_mlp + ple_out;

            if i + 1 < 24 {
                h_in = rms_norm_3d(
                    sum.clone(),
                    &self.layers[i + 1].in_ln_w,
                    self.layers[i + 1].in_ln_eps,
                );
                residual = if let Some(sc) = layer.layer_scalar {
                    sum * sc
                } else {
                    sum
                };
            } else {
                last_sum = Some(sum);
                break;
            }
        }

        let final_h = rms_norm_3d(
            last_sum.ok_or_else(|| SemanticError::Engine("empty EG2 backbone".to_owned()))?,
            &self.final_norm_w,
            self.final_norm_eps,
        );
        let projected = matmul3(final_h, &self.emb_proj_w);
        let raw = tensor_to_f32_vec(projected)?;
        let mut out = Vec::with_capacity(bsz);
        for (b, &vl) in valid_lens.iter().enumerate() {
            let mut mean = vec![0.0f32; 768];
            let cnt = (vl as f32).max(1e-9);
            for t in 0..vl {
                let src = (b * seq + t) * 768;
                for d in 0..768 {
                    mean[d] += raw[src + d];
                }
            }
            for x in &mut mean {
                *x /= cnt;
            }
            l2_normalize(&mut mean);
            out.push(mean);
        }
        Ok(out)
    }

    fn forward_images_same_grid(
        &self,
        vision: &BurnEg2Vision,
        pixels_flat: Vec<f32>,
        pos_ids: &[i32],
        bsz: usize,
        pw: usize,
        ph: usize,
    ) -> Result<Vec<Vec<f32>>, SemanticError> {
        let img_feats = vision.forward_same_grid_batch(pixels_flat, pos_ids, bsz, pw, ph);
        let soft = img_feats.dims()[1];
        let prefix = self.embed_tokens_batch(&vec![vec![2, 255_999]; bsz]);
        let suffix = self.embed_tokens_batch(&vec![vec![258_882, 1]; bsz]);
        let embeds = Tensor::cat(vec![prefix, img_feats, suffix], 1);
        let seq = soft + 4;
        self.forward_embeds(embeds, &vec![seq; bsz])
    }

    fn forward_texts(&self, ids_batch: &[Vec<i32>]) -> Result<Vec<Vec<f32>>, SemanticError> {
        if ids_batch.is_empty() {
            return Ok(Vec::new());
        }
        let max_len = ids_batch.iter().map(|v| v.len()).max().unwrap_or(2);
        let valid_lens: Vec<usize> = ids_batch.iter().map(|v| v.len()).collect();
        let padded: Vec<Vec<i32>> = ids_batch
            .iter()
            .map(|v| {
                let mut p = v.clone();
                p.resize(max_len, 0);
                p
            })
            .collect();
        let embeds = self.embed_tokens_batch(&padded);
        self.forward_embeds(embeds, &valid_lens)
    }

    fn forward_audio_features(
        &self,
        audio_features: Vec<f32>,
        num_tokens: usize,
    ) -> Result<Vec<f32>, SemanticError> {
        let aud_t = Tensor::<3>::from_data(
            TensorData::new(audio_features, [1, num_tokens, 512]),
            (&self.device, self.dtype),
        );
        // <bos>=2, <|audio>=256000, [audio_features], <audio|>=258883, <eos>=1
        let prefix = self.embed_tokens_batch(&[vec![2, 256_000]]);
        let suffix = self.embed_tokens_batch(&[vec![258_883, 1]]);
        let embeds = Tensor::cat(vec![prefix, aud_t, suffix], 1);
        let mut out = self.forward_embeds(embeds, &[num_tokens + 4])?;
        out.pop()
            .ok_or_else(|| SemanticError::Engine("empty EG2 audio embedding".to_owned()))
    }
}

// =========================================================================
// Public BurnSemanticEngine + LocalSemanticEngine facade
// =========================================================================

enum LoadedVision {
    Siglip2(Box<BurnSiglip2Vision>),
    Eg2(Box<BurnEg2Vision>),
}

enum LoadedText {
    Siglip2(Box<BurnSiglip2Text>),
    Eg2(Box<BurnEg2Backbone>),
}

/// Pure-Rust GPU semantic engine powered by `burn 0.22.1` (`wgpu` + Vulkan/Metal + fusion).
/// Loads weights lazily directly from the already-downloaded ONNX files and wraps every GPU
/// operation in `catch_unwind` with transparent fallback to `RtenSemanticEngine` (CPU).
pub struct BurnSemanticEngine {
    profile: SemanticModelProfile,
    model_dir: PathBuf,
    eg2_max_soft_tokens: usize,
    device_info: ComputeDeviceInfo,
    device_id: DeviceId,
    dtype: DType,
    vision: Mutex<Option<LoadedVision>>,
    text: Mutex<Option<LoadedText>>,
    tokenizer: Mutex<Option<Tokenizer>>,
    gpu_failed: AtomicBool,
    cpu_fallback: RtenSemanticEngine,
}

impl BurnSemanticEngine {
    pub fn open_from_dir(
        profile: SemanticModelProfile,
        model_dir: PathBuf,
        preference: ComputeDevicePreference,
    ) -> Result<Self, SemanticError> {
        let candidate = select_gpu_candidate(preference).ok_or_else(|| {
            SemanticError::Engine("no eligible hardware GPU adapter found".to_owned())
        })?;
        let cpu_fallback = RtenSemanticEngine::open_from_dir(profile, model_dir.clone())?;
        let dtype = if candidate.info.supports_f16 {
            DType::F16
        } else {
            DType::F32
        };
        Ok(Self {
            profile,
            model_dir,
            eg2_max_soft_tokens: DEFAULT_EG2_SOFT_TOKENS,
            device_info: candidate.info,
            device_id: candidate.device_id,
            dtype,
            vision: Mutex::new(None),
            text: Mutex::new(None),
            tokenizer: Mutex::new(None),
            gpu_failed: AtomicBool::new(false),
            cpu_fallback,
        })
    }

    pub fn with_eg2_max_soft_tokens(mut self, max_soft_tokens: usize) -> Self {
        let clamped = match max_soft_tokens {
            0..=70 => 70,
            71..=140 => 140,
            _ => MAX_EG2_SOFT_TOKENS,
        };
        self.eg2_max_soft_tokens = clamped;
        self.cpu_fallback = self.cpu_fallback.with_eg2_max_soft_tokens(clamped);
        self
    }

    pub fn active_device(&self) -> ComputeDeviceInfo {
        if self.gpu_failed.load(Ordering::Acquire) {
            cpu_device_info()
        } else {
            self.device_info.clone()
        }
    }

    pub fn unload(&self) {
        *self.vision.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.text.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.tokenizer.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.cpu_fallback.unload();
    }

    pub fn is_loaded(&self) -> bool {
        let gv = self
            .vision
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        let gt = self
            .text
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        gv || gt || self.cpu_fallback.is_loaded()
    }

    /// Returns the loaded state when it can be read without waiting on inference.
    pub fn try_is_loaded(&self) -> Option<bool> {
        if self.vision.try_lock().ok()?.is_some() || self.text.try_lock().ok()?.is_some() {
            Some(true)
        } else {
            self.cpu_fallback.try_is_loaded()
        }
    }

    fn device(&self) -> Device {
        Device::from(WgpuDevice::from_id(self.device_id))
    }

    fn mark_gpu_failed(&self) {
        self.gpu_failed.store(true, Ordering::Release);
        *self.vision.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.text.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn run_gpu_guarded<T>(&self, f: impl FnOnce() -> Result<T, SemanticError>) -> Option<T> {
        if self.gpu_failed.load(Ordering::Acquire) {
            return None;
        }
        match catch_unwind(AssertUnwindSafe(f)) {
            Ok(Ok(val)) => Some(val),
            Ok(Err(_)) | Err(_) => {
                self.mark_gpu_failed();
                None
            }
        }
    }

    fn with_tokenizer<R>(
        &self,
        f: impl FnOnce(&Tokenizer) -> Result<R, SemanticError>,
    ) -> Result<R, SemanticError> {
        let mut guard = self
            .tokenizer
            .lock()
            .map_err(|_| SemanticError::Engine("tokenizer lock poisoned".to_owned()))?;
        if guard.is_none() {
            let loaded = Tokenizer::from_file(self.model_dir.join("tokenizer.json"))
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            *guard = Some(loaded);
        }
        let tok = guard
            .as_ref()
            .ok_or_else(|| SemanticError::Engine("tokenizer unavailable".to_owned()))?;
        f(tok)
    }

    fn ensure_vision<'a>(
        &self,
        guard: &'a mut Option<LoadedVision>,
    ) -> Result<&'a LoadedVision, SemanticError> {
        if guard.is_none() {
            if self.gpu_failed.load(Ordering::Acquire) {
                return Err(SemanticError::Engine(
                    "GPU engine has failed; vision model not reloaded".to_owned(),
                ));
            }
            let loaded = match self.profile {
                SemanticModelProfile::CompactSiglip2 => {
                    LoadedVision::Siglip2(Box::new(BurnSiglip2Vision::load(
                        &self.model_dir.join("vision_model_int8.onnx"),
                        self.device(),
                        self.dtype,
                    )?))
                }
                SemanticModelProfile::MaxEmbeddingGemma2 => {
                    LoadedVision::Eg2(Box::new(BurnEg2Vision::load(
                        &self.model_dir.join("vision_encoder_fp16.onnx"),
                        self.device(),
                        self.dtype,
                    )?))
                }
            };
            *guard = Some(loaded);
        }
        guard
            .as_ref()
            .ok_or_else(|| SemanticError::Engine("GPU vision model unavailable".to_owned()))
    }

    fn ensure_text<'a>(
        &self,
        guard: &'a mut Option<LoadedText>,
    ) -> Result<&'a LoadedText, SemanticError> {
        if guard.is_none() {
            if self.gpu_failed.load(Ordering::Acquire) {
                return Err(SemanticError::Engine(
                    "GPU engine has failed; text model not reloaded".to_owned(),
                ));
            }
            let loaded = match self.profile {
                SemanticModelProfile::CompactSiglip2 => {
                    LoadedText::Siglip2(Box::new(BurnSiglip2Text::load(
                        &self.model_dir.join("text_model_int8.onnx"),
                        self.device(),
                        self.dtype,
                    )?))
                }
                SemanticModelProfile::MaxEmbeddingGemma2 => {
                    LoadedText::Eg2(Box::new(BurnEg2Backbone::load(
                        &self.model_dir.join("model_fp16.onnx"),
                        self.device(),
                        self.dtype,
                    )?))
                }
            };
            *guard = Some(loaded);
        }
        guard
            .as_ref()
            .ok_or_else(|| SemanticError::Engine("GPU text model unavailable".to_owned()))
    }

    fn encode_siglip2_ids(&self, texts: &[String]) -> Result<Vec<Vec<i32>>, SemanticError> {
        self.with_tokenizer(|tok| {
            let mut out = Vec::with_capacity(texts.len());
            for text in texts {
                let clipped: String = text.trim().chars().take(512).collect();
                let lower = clipped.to_lowercase();
                let encoded = tok
                    .encode(lower.as_str(), false)
                    .map_err(|err| SemanticError::Engine(err.to_string()))?;
                let mut ids: Vec<i32> = encoded
                    .get_ids()
                    .iter()
                    .take(63)
                    .map(|&id| id as i32)
                    .collect();
                ids.push(1);
                while ids.len() < 64 {
                    ids.push(1);
                }
                out.push(ids);
            }
            Ok(out)
        })
    }

    fn encode_eg2_ids(&self, prompts: &[String]) -> Result<Vec<Vec<i32>>, SemanticError> {
        self.with_tokenizer(|tok| {
            let mut out = Vec::with_capacity(prompts.len());
            for prompt in prompts {
                let clipped: String = prompt.chars().take(16_000).collect();
                let encoded = tok
                    .encode(clipped.as_str(), false)
                    .map_err(|err| SemanticError::Engine(err.to_string()))?;
                let mut ids = Vec::with_capacity(encoded.get_ids().len().min(2046) + 2);
                ids.push(2i32);
                ids.extend(encoded.get_ids().iter().take(2046).map(|&id| id as i32));
                ids.push(1i32);
                if ids.len() < 2 {
                    ids = vec![2, 1];
                }
                out.push(ids);
            }
            Ok(out)
        })
    }

    fn run_gpu_images(&self, frames: &[(&[u8], u32, u32)]) -> Result<Vec<Vec<f32>>, SemanticError> {
        match self.profile {
            SemanticModelProfile::CompactSiglip2 => {
                let mut v_guard = self
                    .vision
                    .lock()
                    .map_err(|_| SemanticError::Engine("GPU vision lock poisoned".to_owned()))?;
                let LoadedVision::Siglip2(vis) = self.ensure_vision(&mut v_guard)? else {
                    return Err(SemanticError::Engine(
                        "mismatched GPU vision model".to_owned(),
                    ));
                };
                vis.forward_rgb8_batch(frames)
            }
            SemanticModelProfile::MaxEmbeddingGemma2 => {
                // Group frames by identical (pw, ph) patch grid so each bucket batches cleanly.
                type Eg2GridBuckets = HashMap<(usize, usize), Vec<(usize, Vec<f32>, Vec<i32>)>>;
                let mut buckets: Eg2GridBuckets = HashMap::new();
                for (orig_idx, &(rgb, width, height)) in frames.iter().enumerate() {
                    let (pix, pos, pw, ph) =
                        eg2_build_image_patches_vec(rgb, width, height, self.eg2_max_soft_tokens);
                    buckets
                        .entry((pw, ph))
                        .or_default()
                        .push((orig_idx, pix, pos));
                }
                let mut v_guard = self
                    .vision
                    .lock()
                    .map_err(|_| SemanticError::Engine("GPU vision lock poisoned".to_owned()))?;
                let LoadedVision::Eg2(vis) = self.ensure_vision(&mut v_guard)? else {
                    return Err(SemanticError::Engine(
                        "mismatched GPU vision model".to_owned(),
                    ));
                };
                let mut t_guard = self
                    .text
                    .lock()
                    .map_err(|_| SemanticError::Engine("GPU backbone lock poisoned".to_owned()))?;
                let LoadedText::Eg2(bb) = self.ensure_text(&mut t_guard)? else {
                    return Err(SemanticError::Engine(
                        "mismatched GPU backbone model".to_owned(),
                    ));
                };

                let mut results = vec![Vec::new(); frames.len()];
                for ((pw, ph), items) in buckets {
                    for chunk in items.chunks(4) {
                        let bsz = chunk.len();
                        let mut pix_cat = Vec::with_capacity(bsz * pw * ph * 768);
                        let mut pos_cat = Vec::with_capacity(bsz * pw * ph * 2);
                        for (_, pix, pos) in chunk {
                            pix_cat.extend_from_slice(pix);
                            pos_cat.extend_from_slice(pos);
                        }
                        let embs =
                            bb.forward_images_same_grid(vis, pix_cat, &pos_cat, bsz, pw, ph)?;
                        for ((orig_idx, _, _), emb) in chunk.iter().zip(embs) {
                            results[*orig_idx] = emb;
                        }
                    }
                }
                Ok(results)
            }
        }
    }

    fn run_gpu_texts(&self, prompts: &[String]) -> Result<Vec<Vec<f32>>, SemanticError> {
        match self.profile {
            SemanticModelProfile::CompactSiglip2 => {
                let ids = self.encode_siglip2_ids(prompts)?;
                let mut t_guard = self
                    .text
                    .lock()
                    .map_err(|_| SemanticError::Engine("GPU text lock poisoned".to_owned()))?;
                let LoadedText::Siglip2(txt) = self.ensure_text(&mut t_guard)? else {
                    return Err(SemanticError::Engine(
                        "mismatched GPU text model".to_owned(),
                    ));
                };
                txt.forward_batch(&ids)
            }
            SemanticModelProfile::MaxEmbeddingGemma2 => {
                let ids = self.encode_eg2_ids(prompts)?;
                let mut t_guard = self
                    .text
                    .lock()
                    .map_err(|_| SemanticError::Engine("GPU backbone lock poisoned".to_owned()))?;
                let LoadedText::Eg2(bb) = self.ensure_text(&mut t_guard)? else {
                    return Err(SemanticError::Engine(
                        "mismatched GPU backbone model".to_owned(),
                    ));
                };
                // Batch up to 8 short/medium sequences together.
                let mut out = Vec::with_capacity(ids.len());
                for chunk in ids.chunks(8) {
                    out.extend(bb.forward_texts(chunk)?);
                }
                Ok(out)
            }
        }
    }
}

impl SemanticEngine for BurnSemanticEngine {
    fn model_id(&self) -> &str {
        self.profile.model_id()
    }

    fn dim(&self) -> usize {
        self.profile.dim()
    }

    fn min_similarity_threshold(&self) -> f32 {
        self.profile.min_similarity_threshold()
    }

    fn similarity_thresholds(&self) -> SemanticThresholds {
        self.profile.similarity_thresholds()
    }

    fn supports_long_text(&self) -> bool {
        self.cpu_fallback.supports_long_text()
    }

    fn supports_audio(&self) -> bool {
        self.cpu_fallback.supports_audio()
    }

    fn preferred_visual_batch_size(&self) -> usize {
        if self.gpu_failed.load(Ordering::Relaxed) {
            return 1;
        }
        match self.profile {
            SemanticModelProfile::CompactSiglip2 => 8,
            SemanticModelProfile::MaxEmbeddingGemma2 => 4,
        }
    }

    fn embed_rgb8(&self, rgb: &[u8], width: u32, height: u32) -> Result<Vec<f32>, SemanticError> {
        if width == 0 || height == 0 || rgb.len() < (width as usize) * (height as usize) * 3 {
            return Err(SemanticError::Engine(
                "invalid RGB8 image buffer".to_owned(),
            ));
        }
        if let Some(mut vecs) =
            self.run_gpu_guarded(|| self.run_gpu_images(&[(rgb, width, height)]))
            && let Some(first) = vecs.pop()
        {
            return Ok(first);
        }
        self.cpu_fallback.embed_rgb8(rgb, width, height)
    }

    fn embed_rgb8_batch(
        &self,
        frames: &[(&[u8], u32, u32)],
    ) -> Result<Vec<Vec<f32>>, SemanticError> {
        for &(rgb, width, height) in frames {
            if width == 0 || height == 0 || rgb.len() < (width as usize) * (height as usize) * 3 {
                return Err(SemanticError::Engine(
                    "invalid RGB8 image buffer".to_owned(),
                ));
            }
        }
        if let Some(vecs) = self.run_gpu_guarded(|| self.run_gpu_images(frames)) {
            return Ok(vecs);
        }
        self.cpu_fallback.embed_rgb8_batch(frames)
    }

    fn embed_text_query(&self, query: &str) -> Result<Vec<f32>, SemanticError> {
        let prompt = match self.profile {
            SemanticModelProfile::CompactSiglip2 => query.trim().to_owned(),
            SemanticModelProfile::MaxEmbeddingGemma2 => {
                format!("task: search result | query: {}", query.trim())
            }
        };
        if let Some(mut vecs) = self.run_gpu_guarded(|| self.run_gpu_texts(&[prompt]))
            && let Some(first) = vecs.pop()
        {
            return Ok(first);
        }
        self.cpu_fallback.embed_text_query(query)
    }

    fn embed_text_document(&self, title: &str, text: &str) -> Result<Vec<f32>, SemanticError> {
        let prompt = format_document_prompt(self.profile, title, text);
        if let Some(mut vecs) = self.run_gpu_guarded(|| self.run_gpu_texts(&[prompt]))
            && let Some(first) = vecs.pop()
        {
            return Ok(first);
        }
        self.cpu_fallback.embed_text_document(title, text)
    }

    fn embed_text_documents_batch(
        &self,
        docs: &[(&str, &str)],
    ) -> Result<Vec<Vec<f32>>, SemanticError> {
        if docs.is_empty() {
            return Ok(Vec::new());
        }
        let prompts: Vec<String> = docs
            .iter()
            .map(|(t, body)| format_document_prompt(self.profile, t, body))
            .collect();
        if let Some(vecs) = self.run_gpu_guarded(|| self.run_gpu_texts(&prompts)) {
            return Ok(vecs);
        }
        self.cpu_fallback.embed_text_documents_batch(docs)
    }

    fn embed_audio_pcm16k(&self, pcm_16k: &[f32]) -> Result<Vec<f32>, SemanticError> {
        if self.profile == SemanticModelProfile::MaxEmbeddingGemma2
            && !self.gpu_failed.load(Ordering::Relaxed)
            && let Ok((aud_feats, num_tokens)) =
                self.cpu_fallback.extract_eg2_audio_features(pcm_16k)
            && let Some(vec) = self.run_gpu_guarded(|| {
                let mut t_guard = self
                    .text
                    .lock()
                    .map_err(|_| SemanticError::Engine("GPU backbone lock poisoned".to_owned()))?;
                let LoadedText::Eg2(bb) = self.ensure_text(&mut t_guard)? else {
                    return Err(SemanticError::Engine(
                        "mismatched GPU backbone model".to_owned(),
                    ));
                };
                bb.forward_audio_features(aud_feats, num_tokens)
            })
        {
            return Ok(vec);
        }
        self.cpu_fallback.embed_audio_pcm16k(pcm_16k)
    }
}

fn format_document_prompt(profile: SemanticModelProfile, title: &str, text: &str) -> String {
    match profile {
        SemanticModelProfile::CompactSiglip2 => {
            if title.trim().is_empty() {
                text.trim().to_owned()
            } else if text.trim().is_empty() {
                title.trim().to_owned()
            } else {
                format!("{} {}", title.trim(), text.trim())
            }
        }
        SemanticModelProfile::MaxEmbeddingGemma2 => {
            let t = title.trim();
            let title_field = if t.is_empty() { "none" } else { t };
            format!("title: {title_field} | text: {}", text.trim())
        }
    }
}

/// Unified local semantic engine selecting Burn GPU or `rten` CPU according to
/// `ComputeDevicePreference`, with seamless CPU fallback and idle RAM/VRAM unloading.
pub enum LocalSemanticEngine {
    Gpu(Box<BurnSemanticEngine>),
    Cpu(Box<RtenSemanticEngine>),
}

impl LocalSemanticEngine {
    pub fn open_default(
        profile: SemanticModelProfile,
        preference: ComputeDevicePreference,
    ) -> Result<Self, SemanticError> {
        let status = crate::semantic::semantic_model_status(profile);
        let dir = status.install_dir.ok_or(SemanticError::NoCacheDir)?;
        if !status.installed {
            return Err(SemanticError::ModelsMissing { profile, dir });
        }
        Self::open_from_dir(profile, dir, preference)
    }

    pub fn open_from_dir(
        profile: SemanticModelProfile,
        model_dir: PathBuf,
        preference: ComputeDevicePreference,
    ) -> Result<Self, SemanticError> {
        if preference != ComputeDevicePreference::CpuOnly
            && let Ok(gpu) =
                BurnSemanticEngine::open_from_dir(profile, model_dir.clone(), preference)
        {
            return Ok(Self::Gpu(Box::new(gpu)));
        }
        Ok(Self::Cpu(Box::new(RtenSemanticEngine::open_from_dir(
            profile, model_dir,
        )?)))
    }

    pub fn with_eg2_max_soft_tokens(self, max_soft_tokens: usize) -> Self {
        match self {
            Self::Gpu(g) => Self::Gpu(Box::new(g.with_eg2_max_soft_tokens(max_soft_tokens))),
            Self::Cpu(c) => Self::Cpu(Box::new(c.with_eg2_max_soft_tokens(max_soft_tokens))),
        }
    }

    pub fn active_device(&self) -> ComputeDeviceInfo {
        match self {
            Self::Gpu(g) => g.active_device(),
            Self::Cpu(_) => cpu_device_info(),
        }
    }

    pub fn unload(&self) {
        match self {
            Self::Gpu(g) => g.unload(),
            Self::Cpu(c) => c.unload(),
        }
    }

    pub fn is_loaded(&self) -> bool {
        match self {
            Self::Gpu(g) => g.is_loaded(),
            Self::Cpu(c) => c.is_loaded(),
        }
    }

    /// Returns the loaded state when it can be read without waiting on inference.
    pub fn try_is_loaded(&self) -> Option<bool> {
        match self {
            Self::Gpu(g) => g.try_is_loaded(),
            Self::Cpu(c) => c.try_is_loaded(),
        }
    }
}

impl SemanticEngine for LocalSemanticEngine {
    fn model_id(&self) -> &str {
        match self {
            Self::Gpu(g) => g.model_id(),
            Self::Cpu(c) => c.model_id(),
        }
    }

    fn dim(&self) -> usize {
        match self {
            Self::Gpu(g) => g.dim(),
            Self::Cpu(c) => c.dim(),
        }
    }

    fn min_similarity_threshold(&self) -> f32 {
        match self {
            Self::Gpu(g) => g.min_similarity_threshold(),
            Self::Cpu(c) => c.min_similarity_threshold(),
        }
    }

    fn similarity_thresholds(&self) -> SemanticThresholds {
        match self {
            Self::Gpu(g) => g.similarity_thresholds(),
            Self::Cpu(c) => c.similarity_thresholds(),
        }
    }

    fn supports_long_text(&self) -> bool {
        match self {
            Self::Gpu(g) => g.supports_long_text(),
            Self::Cpu(c) => c.supports_long_text(),
        }
    }

    fn supports_audio(&self) -> bool {
        match self {
            Self::Gpu(g) => g.supports_audio(),
            Self::Cpu(c) => c.supports_audio(),
        }
    }

    fn preferred_visual_batch_size(&self) -> usize {
        match self {
            Self::Gpu(g) => g.preferred_visual_batch_size(),
            Self::Cpu(c) => c.preferred_visual_batch_size(),
        }
    }

    fn embed_rgb8(&self, rgb: &[u8], width: u32, height: u32) -> Result<Vec<f32>, SemanticError> {
        match self {
            Self::Gpu(g) => g.embed_rgb8(rgb, width, height),
            Self::Cpu(c) => c.embed_rgb8(rgb, width, height),
        }
    }

    fn embed_rgb8_batch(
        &self,
        frames: &[(&[u8], u32, u32)],
    ) -> Result<Vec<Vec<f32>>, SemanticError> {
        match self {
            Self::Gpu(g) => g.embed_rgb8_batch(frames),
            Self::Cpu(c) => c.embed_rgb8_batch(frames),
        }
    }

    fn embed_text_query(&self, query: &str) -> Result<Vec<f32>, SemanticError> {
        match self {
            Self::Gpu(g) => g.embed_text_query(query),
            Self::Cpu(c) => c.embed_text_query(query),
        }
    }

    fn embed_text_document(&self, title: &str, text: &str) -> Result<Vec<f32>, SemanticError> {
        match self {
            Self::Gpu(g) => g.embed_text_document(title, text),
            Self::Cpu(c) => c.embed_text_document(title, text),
        }
    }

    fn embed_text_documents_batch(
        &self,
        docs: &[(&str, &str)],
    ) -> Result<Vec<Vec<f32>>, SemanticError> {
        match self {
            Self::Gpu(g) => g.embed_text_documents_batch(docs),
            Self::Cpu(c) => c.embed_text_documents_batch(docs),
        }
    }

    fn embed_audio_pcm16k(&self, pcm_16k: &[f32]) -> Result<Vec<f32>, SemanticError> {
        match self {
            Self::Gpu(g) => g.embed_audio_pcm16k(pcm_16k),
            Self::Cpu(c) => c.embed_audio_pcm16k(pcm_16k),
        }
    }
}
