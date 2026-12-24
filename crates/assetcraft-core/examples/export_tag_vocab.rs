use std::path::PathBuf;

use assetcraft::{
    ComputeDevicePreference, LocalSemanticEngine, SemanticEngine, SemanticModelProfile,
    encode_tag_vocab_cache, precompute_builtin_tag_vocabulary,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("Usage: export_tag_vocab <compact|max> <output.bin>");
        std::process::exit(2);
    }
    let profile = match args[1].as_str() {
        "compact" => SemanticModelProfile::CompactSiglip2,
        "max" => SemanticModelProfile::MaxEmbeddingGemma2,
        other => {
            eprintln!("Unknown profile '{other}' (expected 'compact' or 'max')");
            std::process::exit(2);
        }
    };
    let output = PathBuf::from(&args[2]);
    let started = std::time::Instant::now();
    let engine = LocalSemanticEngine::open_default(profile, ComputeDevicePreference::Auto)?;
    let vectors = precompute_builtin_tag_vocabulary(&engine)?;
    let encoded = encode_tag_vocab_cache(engine.model_id(), &vectors);
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&output, &encoded)?;
    eprintln!(
        "Exported {} tag vectors for {} ({} bytes) in {:.2}s -> {}",
        vectors.len(),
        engine.model_id(),
        encoded.len(),
        started.elapsed().as_secs_f32(),
        output.display()
    );
    Ok(())
}
