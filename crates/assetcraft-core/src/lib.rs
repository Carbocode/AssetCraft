#![forbid(unsafe_code)]

pub mod blender_preview;
mod eagle_import;
pub mod extensions;
mod formats;
pub mod indexer;
#[doc(hidden)]
#[cfg(not(target_arch = "wasm32"))]
pub mod ipc;
pub mod local_file;
mod managed;
mod managed_content;
mod managed_resources;
pub mod model_folders;
pub mod ocr;
pub mod palette;
mod phase1;
mod phase3;
pub mod phash;
pub mod provenance;
mod relink;
pub mod search;
pub mod semantic;
pub mod semantic_gpu;
pub mod text_preview;
mod watch_folders;
pub use eagle_import::{EagleImportOptions, EagleImportReport, EagleRejectedItem};
pub use extensions::{
    ActionAccepts, ActionCapability, ActionCategory, ActionExecutionReport, ActionRunResult,
    AssetMetadataUpdate, EXTENSION_API_MAJOR, EXTENSION_API_MINOR, EXTENSION_API_VERSION,
    EXTENSIONS_DIR_ENV, Entrypoint, ExtensionAssetInput, ExtensionEntryState, ExtensionError,
    ExtensionLoadError, ExtensionManifest, ExtensionPermission, ExtensionProgress,
    ExtensionRegistry, ExtensionsState, FieldKind, FieldSchema, InstalledExtension,
    MANIFEST_FILE_NAME, OsEntrypoint, PROTOCOL_VERSION, ProducedFileSpec, SelectOption,
    SourceAuthMode, SourceAuthStart, SourceAuthStatus, SourceCapability, SourceDownloadResult,
    SourceImportReport, SourceItem, SourceSearchResult, SourceVariant, asset_kind_for_format,
    compute_installation_fingerprint, default_extensions_dir, discover_extensions,
    discover_extensions_with_state_path, extension_source_auth_complete,
    extension_source_auth_start, extension_source_auth_status, extension_source_search,
    extensions_state_path, import_from_extension_source, load_extensions_state,
    load_extensions_state_from_path, load_manifest_from_dir, run_extension_action_on_catalog,
    save_extensions_state, save_extensions_state_to_path, validate_api_version,
};
pub use formats::Format;
pub use indexer::{AssetMeta, AssetText, ExtractedIndex};
#[cfg(not(target_arch = "wasm32"))]
pub use ipc::{ActiveIpcCatalog, AssetCraftIpcServer, CatalogAssetProvider, asset_moniker};
pub use managed::VerifiedOriginals;
pub use managed_content::{CompactedManaged, ManagedAssetFile, ManagedDependent};
pub use model_folders::{SharedModelFolder, discover_shared_model_folders};
pub use ocr::{
    DEFAULT_BACKGROUND_PDF_MAX_PAGES, OCRS_ENGINE_ID, OcrDownloadProgress, OcrEngine, OcrError,
    OcrModelPaths, OcrModelStatus, OcrsEngine, PDF_NATIVE_TEXT_MIN_CHARS, STAGE_METADATA,
    STAGE_OCR, download_ocrs_models, is_ocr_eligible_format, ocrs_model_status,
};
pub use palette::{
    PaletteColor, PaletteExportFormat, PaletteSummary, format_palette, palette_slug,
    palette_to_css, palette_to_gpl, palette_to_json, palette_to_tailwind,
};
pub use phase1::{OcrBatchReport, ReconcileReport};
pub use phase3::{
    PrecomputedTagVector, SemanticEmbedReport, SemanticStats, SimilarAssetMatch, TagSuggestion,
};
pub use provenance::{
    AssetLicense, AssetProvenance, C2PA_ISOBMFF_UUID, C2paStatus, LICENSE_PRESETS, LicenseUpdate,
    extract_provenance_from_bytes, sanitize_license_id,
};
pub use relink::{RelinkIssue, RelinkPlan};
pub use search::{
    ColorFilter, DuplicateGroup, DuplicateKind, OrientationFilter, ParsedQuery, SearchMode,
    SmartFolder, SmartFolderRules, TagInfo, parse_search_query,
};
pub use semantic::{
    AudioPcmProvider, AudioSegment, BUILTIN_TAG_VOCABULARY, ComputeDeviceInfo,
    ComputeDevicePreference, CoreVisualFrameProvider, DEFAULT_EG2_SOFT_TOKENS,
    EMBEDDINGGEMMA2_MODEL_ID, EmbeddingModality, GEMMA4_AUDIO_MAX_SAMPLES,
    GEMMA4_AUDIO_SAMPLE_RATE, InMemoryVectorIndex, MAX_EG2_SOFT_TOKENS, NoopAudioProvider,
    QuantizedEmbedding, RtenSemanticEngine, SIGLIP2_MODEL_ID, STAGE_SEMANTIC_AUDIO,
    STAGE_SEMANTIC_TEXT, STAGE_SEMANTIC_VISUAL, SemanticAudioAddonStatus, SemanticDownloadProgress,
    SemanticEngine, SemanticError, SemanticModelProfile, SemanticModelStatus, SemanticThresholds,
    StoredEmbedding, VisualFrame, VisualFrameProvider, bundled_tag_vocab_cache,
    chunk_text_segments, compute_gemma4_log_mel_16k, cosine_similarity_f32_i8,
    cosine_similarity_i8_pair, decode_asset_rgb8_for_embedding, decode_external_image_rgb8,
    decode_tag_vocab_cache, delete_semantic_audio_addon, delete_semantic_models,
    download_semantic_audio_addon, download_semantic_models, encode_tag_vocab_cache,
    import_semantic_audio_addon_from_dir, import_semantic_models_from_dir, is_rich_visual_format,
    is_visual_embedding_eligible, l2_normalize, load_tag_vocab_disk_cache,
    precompute_builtin_tag_vocabulary, primary_semantic_model_dir, rgba_to_rgb8_white_bg,
    save_tag_vocab_disk_cache, semantic_audio_addon_status, semantic_model_status,
    tag_vocab_cache_path,
};
pub use semantic_gpu::{
    BurnSemanticEngine, LocalSemanticEngine, probe_compute_devices, select_compute_device,
};
pub use watch_folders::{WatchFolder, WatchScanSummary};

use chrono::Utc;
use craft::atomic::{AtomicFs, RealFs};
use craft::image_codecs::{Detection, Format as ImageCodec, PrefixDetector};
use craft::sniff::HEAD;
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection, SqliteSynchronous};
use sqlx::{Connection, Row};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error as StdError;
use std::fmt;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const APPLICATION_ID: u32 = 0x5354_4346;
const SCHEMA_BASELINE: u32 = 6;
const COMMENT_IDS_VERSION: u32 = 8;
const RASTER_VERSION: u32 = 9;
const DOCUMENT_VERSION: u32 = 10;
const VIDEO_VERSION: u32 = 11;
const MODEL_VERSION: u32 = 12;
const EXTENDED_ASSET_VERSION: u32 = 13;
const LIBRARY_KIND_VERSION: u32 = 14;
const MANAGED_CONTENT_VERSION: u32 = 15;
const SHARED_PRIMARY_VERSION: u32 = 16;
const LIBRARY_FORMAT_SCHEMA_VERSION: u32 = 17;
const CONTENT_LIBRARY_VERSION: u32 = 18;
const PERFORMANCE_INDEXES_VERSION: u32 = 19;
const PHASE1_INTELLIGENCE_VERSION: u32 = 20;
const PHASE2_OCR_STAGE_VERSION: u32 = 21;
const PHASE3_SEMANTIC_VERSION: u32 = 22;
const FTS_ROWID_VERSION: u32 = 23;
const CURSOR_INDEX_VERSION: u32 = 24;
const FORCED_OCR_VERSION: u32 = 25;
const STAGE_REVISION_VERSION: u32 = 26;
const PROVENANCE_LICENSE_VERSION: u32 = 27;
const WATCH_FOLDERS_VERSION: u32 = 28;
const TIMED_COMMENTS_VERSION: u32 = 29;
const CATEGORY_ORDER_VERSION: u32 = 30;
const SCHEMA_VERSION: u32 = CATEGORY_ORDER_VERSION;
const LIBRARY_FORMAT_VERSION: u32 = 1;
const CONTENT_LIBRARY_FORMAT: u32 = 2;
const CATEGORY_ORDER_SCHEMA: &str = include_str!("../migrations/schema_30.sql");
const TIMED_COMMENTS_SCHEMA: &str = include_str!("../migrations/schema_29.sql");
const WATCH_FOLDERS_SCHEMA: &str = include_str!("../migrations/schema_28.sql");
const PROVENANCE_LICENSE_SCHEMA: &str = include_str!("../migrations/schema_27.sql");
const STAGE_REVISION_SCHEMA: &str = include_str!("../migrations/schema_26.sql");
const FORCED_OCR_SCHEMA: &str = include_str!("../migrations/schema_25.sql");
const CURSOR_INDEX_SCHEMA: &str = include_str!("../migrations/schema_24.sql");
const FTS_ROWID_SCHEMA: &str = include_str!("../migrations/schema_23.sql");
const PHASE3_SEMANTIC_SCHEMA: &str = include_str!("../migrations/schema_22.sql");
const PHASE2_OCR_STAGE_SCHEMA: &str = include_str!("../migrations/schema_21.sql");
const PHASE1_INTELLIGENCE_SCHEMA: &str = include_str!("../migrations/schema_20.sql");
const PERFORMANCE_INDEXES_SCHEMA: &str = include_str!("../migrations/schema_19.sql");
const CONTENT_LIBRARY_SCHEMA: &str = include_str!("../migrations/schema_18.sql");
const SCHEMA: &str = include_str!("../migrations/schema.sql");
const POINT_COMMENTS_SCHEMA: &str = include_str!("../migrations/schema_7.sql");
const COMMENT_IDS_SCHEMA: &str = include_str!("../migrations/schema_8.sql");
const RASTER_SCHEMA: &str = include_str!("../migrations/schema_9.sql");
const DOCUMENT_SCHEMA: &str = include_str!("../migrations/schema_10.sql");
const VIDEO_SCHEMA: &str = include_str!("../migrations/schema_11.sql");
const MODEL_SCHEMA: &str = include_str!("../migrations/schema_12.sql");
const EXTENDED_ASSET_SCHEMA: &str = include_str!("../migrations/schema_13.sql");
const LIBRARY_KIND_SCHEMA: &str = include_str!("../migrations/schema_14.sql");
const LIBRARY_FORMAT_SCHEMA: &str = include_str!("../migrations/schema_17.sql");
const SHARED_PRIMARY_SCHEMA: &str = include_str!("../migrations/schema_16.sql");
const MANAGED_CONTENT_SCHEMA: &str = include_str!("../migrations/schema_15.sql");

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Database(sqlx::Error),
    EmptyName,
    EmptyCategoryName,
    CategoryNameExists,
    CategoryMissing,
    InvalidCategoryParent,
    InvalidRating,
    InvalidCommentPoint,
    InvalidCommentTimestamp,
    InvalidCommentText,
    CommentMissing,
    EmptyTagName,
    TagExists,
    UnknownTag,
    UnrecognizedCatalog,
    UnsupportedSchema(u32),
    UnsupportedLibraryFormat(u32),
    InvalidRecord(&'static str),
    UnexpectedJournal(String),
    NotARegularFile,
    UnsupportedImage,
    FileChanged,
    Relink(String),
    EagleImport(String),
    WatchFolder(String),
}

impl Error {
    /// SQLITE_READONLY_ROLLBACK: the catalog has a hot journal that requires a writable
    /// connection to replay before a read-only open can proceed.
    pub fn is_hot_journal(&self) -> bool {
        matches!(
            self,
            Self::Database(sqlx::Error::Database(inner))
                if inner.code().as_deref() == Some("776")
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(out, "{error}"),
            Self::Database(error) => write!(out, "{error}"),
            Self::EmptyName => out.write_str("The library name is empty"),
            Self::EmptyCategoryName => out.write_str("Enter a category name"),
            Self::CategoryNameExists => {
                out.write_str("A category with that name already exists here")
            }
            Self::EmptyTagName => out.write_str("Enter a tag name"),
            Self::TagExists => out.write_str("That tag already exists"),
            Self::UnknownTag => out.write_str("Create the tag in the library before assigning it"),
            Self::InvalidRating => out.write_str("Choose a rating from zero to five stars"),
            Self::CommentMissing => out.write_str("This comment no longer exists on the asset"),
            Self::InvalidCommentPoint => out.write_str("Choose a point inside the image"),
            Self::InvalidCommentTimestamp => {
                out.write_str("Choose a valid non-negative timestamp for this comment")
            }
            Self::InvalidCommentText => {
                out.write_str("Enter a comment of 1 to 4096 characters without null characters")
            }
            Self::CategoryMissing => out.write_str("This category no longer exists"),
            Self::InvalidCategoryParent => {
                out.write_str("Cannot move a category into itself or one of its subcategories")
            }
            Self::UnrecognizedCatalog => out.write_str("This file is not an AssetCraft catalog"),
            Self::UnsupportedSchema(version) => {
                write!(out, "AssetCraft catalog version {version} is unsupported")
            }
            Self::UnsupportedLibraryFormat(version) => {
                write!(out, "AssetCraft library format {version} is unsupported")
            }
            Self::InvalidRecord(field) => write!(out, "Invalid catalog field {field}"),
            Self::UnexpectedJournal(mode) => write!(out, "Unsupported catalog journal mode {mode}"),
            Self::NotARegularFile => out.write_str("Choose a regular file"),
            Self::UnsupportedImage => out.write_str("Expected a recognized creative asset"),
            Self::FileChanged => out.write_str("The original changed while it was being read"),
            Self::Relink(message) => out.write_str(message),
            Self::EagleImport(message) => out.write_str(message),
            Self::WatchFolder(message) => out.write_str(message),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Database(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "lowercase"))]
pub enum LibraryKind {
    #[default]
    Linked,
    Managed,
}

impl LibraryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Linked => "linked",
            Self::Managed => "managed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Library {
    pub id: Uuid,
    pub kind: LibraryKind,
    pub name: String,
    pub created_at_unix_ms: i64,
    pub appearance: Appearance,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub id: Uuid,
    pub path: PathBuf,
    pub managed_compound: bool,
    pub display_name: String,
    pub format: Format,
    pub sha256_at_import: [u8; 32],
    pub imported_at_unix_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum AssetView {
    #[default]
    All,
    Random,
    Recent,
    Favorites,
    Untagged,
    Trash,
    Category(Uuid),
    Tag(String),
    SmartFolder(Uuid),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Category {
    pub id: Uuid,
    pub parent: Option<Uuid>,
    pub name: String,
    pub appearance: CategoryAppearance,
    pub sort_order: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
pub struct Appearance {
    pub icon: String,
    pub color: Option<String>,
}

pub type CategoryAppearance = Appearance;

impl Default for Appearance {
    fn default() -> Self {
        Self {
            icon: "folder".to_owned(),
            color: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AssetState {
    pub favorite: bool,
    pub trashed: bool,
}

#[derive(Debug, Default)]
pub struct AssetDetails {
    pub rating: u8,
    pub notes: String,
    pub source_url: String,
    pub tags: Vec<String>,
    pub categories: Vec<Uuid>,
    pub colors: Vec<PaletteColor>,
    pub meta: Option<AssetMeta>,
    pub text: AssetText,
    pub provenance: Option<AssetProvenance>,
    pub license: AssetLicense,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PointComment {
    pub id: i64,
    /// Relative to the image, from its top-left to its bottom-right.
    pub point: [f64; 2],
    pub body: String,
    /// Optional playback timestamp in milliseconds for video/audio timed comments.
    pub timestamp_ms: Option<u64>,
}

impl PointComment {
    /// Formats `timestamp_ms` as `MM:SS` (or `HH:MM:SS` when `>= 1 hour`), if present.
    pub fn formatted_timestamp(&self) -> Option<String> {
        self.timestamp_ms.map(format_comment_timestamp)
    }
}

/// Formats a playback timestamp in milliseconds as `MM:SS` (or `HH:MM:SS` for >= 1 hour).
pub fn format_comment_timestamp(timestamp_ms: u64) -> String {
    let total_seconds = timestamp_ms / 1000;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

#[derive(Debug, Default)]
pub struct Organization {
    pub assets: HashMap<Uuid, AssetDetails>,
    pub counts: HashMap<AssetView, u64>,
    pub tags: BTreeMap<String, u64>,
    pub tag_infos: BTreeMap<String, TagInfo>,
    pub smart_folders: Vec<SmartFolder>,
    pub licenses: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetadataEdit {
    Tags {
        add: Vec<String>,
        remove: Vec<String>,
    },
    Category {
        id: Uuid,
        linked: bool,
    },
    Rating(u8),
    Notes(String),
    SourceUrl(String),
}

#[derive(Debug)]
pub enum Added {
    Imported(Asset),
    Existing(Asset),
    Rejected { path: PathBuf, error: Error },
}

#[derive(Debug, Default)]
pub struct EmptyTrash {
    pub removed: u64,
    pub failures: Vec<(PathBuf, Error)>,
}

pub struct Catalog {
    library_format_version: u32,
    path: PathBuf,
    db: SqliteConnection,
    library: Library,
    managed_root: Option<PathBuf>,
}

impl Catalog {
    pub async fn create(path: &Path, name: &str) -> Result<Self, Error> {
        Self::create_with_appearance(path, name, &Appearance::default()).await
    }

    pub async fn create_with_appearance(
        path: &Path,
        name: &str,
        appearance: &Appearance,
    ) -> Result<Self, Error> {
        Self::create_with_kind(path, name, appearance, LibraryKind::Linked).await
    }

    pub async fn create_with_kind(
        path: &Path,
        name: &str,
        appearance: &Appearance,
        kind: LibraryKind,
    ) -> Result<Self, Error> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::EmptyName);
        }
        let path = database_path(path)?;
        ensure_catalog_destination_unused(&path)?;
        if kind == LibraryKind::Managed {
            managed::package_root(&path)?;
        }
        // Initialize privately so a failed SQL operation leaves no destination behind.
        let mut db =
            SqliteConnection::connect_with(&catalog_options().filename(":memory:").in_memory(true))
                .await?;
        let library = Library {
            id: Uuid::new_v4(),
            kind,
            name: name.to_owned(),
            created_at_unix_ms: Utc::now().timestamp_millis(),
            appearance: appearance.clone(),
        };
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut db)
            .await?;
        let mut transaction = db.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::raw_sql(SCHEMA).execute(&mut *transaction).await?;
        apply_migrations(&mut transaction, SCHEMA_BASELINE).await?;
        if kind == LibraryKind::Managed {
            managed_content::mark_content_layout(&mut transaction).await?;
        }
        sqlx::query("INSERT INTO library (singleton, id, name, created_at_unix_ms, icon, color, kind) VALUES (1, ?, ?, ?, ?, ?, ?)")
            .bind(library.id.as_bytes().as_slice())
            .bind(&library.name)
            .bind(library.created_at_unix_ms)
            .bind(&appearance.icon)
            .bind(appearance.color.as_deref())
            .bind(kind.as_str())
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&mut db)
            .await?;
        let bytes = db.serialize(None).await?;
        db.close().await?;
        publish_catalog(&path, &bytes)?;
        Self::open(&path).await
    }

    async fn read_library(db: &mut SqliteConnection) -> Result<Library, Error> {
        let row = sqlx::query(
            "SELECT id, name, created_at_unix_ms, icon, color, kind FROM library WHERE singleton = 1",
        )
        .fetch_optional(db)
        .await?
        .ok_or(Error::InvalidRecord("library"))?;
        Ok(Library {
            id: read_id(&row)?,
            kind: match row.try_get::<&str, _>("kind")? {
                "linked" => LibraryKind::Linked,
                "managed" => LibraryKind::Managed,
                _ => return Err(Error::InvalidRecord("library kind")),
            },
            name: row.try_get("name")?,
            created_at_unix_ms: row.try_get("created_at_unix_ms")?,
            appearance: Appearance {
                icon: row.try_get("icon")?,
                color: row.try_get("color")?,
            },
        })
    }

    /// Identify a catalog before moving it to trash without opening it for migration.
    pub async fn validate_for_trash(path: &Path) -> Result<(), Error> {
        let path = database_path(path)?;
        check_header(&path)?;
        let result = async {
            let mut db =
                SqliteConnection::connect_with(&catalog_options().filename(&path).read_only(true))
                    .await?;
            let row: Option<Vec<u8>> =
                sqlx::query_scalar("SELECT id FROM library WHERE singleton = 1")
                    .fetch_optional(&mut db)
                    .await?;
            Uuid::from_slice(row.as_deref().ok_or(Error::InvalidRecord("library"))?)
                .map_err(|_| Error::InvalidRecord("library"))?;
            db.close().await?;
            Ok::<(), Error>(())
        }
        .await;
        match result {
            // SQLITE_READONLY_ROLLBACK: a hot journal needs a writable connection.
            Err(Error::Database(sqlx::Error::Database(error)))
                if error.code().as_deref() == Some("776") =>
            {
                Err(io::Error::other(
                    "This catalog needs SQLite recovery. Open the library, then try moving it to the trash again.",
                ).into())
            }
            result => result,
        }
    }

    pub async fn open(path: &Path) -> Result<Self, Error> {
        Self::open_catalog(path, false).await
    }

    /// Open a catalog without persisting schema upgrades or writing to the database file on disk.
    /// Older catalogs are migrated in a private in-memory copy.
    pub async fn open_read_only(path: &Path) -> Result<Self, Error> {
        Self::open_catalog(path, true).await
    }

    /// Inspect the on-disk versions before the desktop requests a writable open.
    pub async fn needs_upgrade(path: &Path) -> Result<bool, Error> {
        let path = database_path(path)?;
        check_header(&path)?;
        match Self::inspect_upgrade(&path).await {
            Err(Error::Database(sqlx::Error::Database(error)))
                if error.code().as_deref() == Some("776") =>
            {
                // A read on a writable connection lets SQLite replay its hot rollback
                // journal. No migration or layout-changing operation runs here.
                let mut db =
                    SqliteConnection::connect_with(&catalog_options().filename(&path)).await?;
                let recovery = sqlx::query("SELECT id FROM library LIMIT 1")
                    .fetch_one(&mut db)
                    .await;
                let closed = db.close().await;
                recovery?;
                closed?;
                Self::inspect_upgrade(&path).await
            }
            result => result,
        }
    }

    async fn inspect_upgrade(path: &Path) -> Result<bool, Error> {
        let mut db =
            SqliteConnection::connect_with(&catalog_options().filename(path).read_only(true))
                .await?;
        let schema: u32 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut db)
            .await?;
        let needs = if schema == SCHEMA_VERSION {
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM library, library_format WHERE kind = 'managed' AND version = 1)").fetch_one(&mut db).await?
        } else {
            true
        };
        db.close().await?;
        Ok(needs)
    }

    /// Copy the SQLite snapshot and the associated package files under a shared catalog lock.
    pub async fn copy_before_upgrade(
        path: &Path,
        destination: &Path,
        copy_files: impl FnOnce() -> io::Result<()>,
    ) -> Result<(), Error> {
        let path = database_path(path)?;
        check_header(&path)?;
        let mut db =
            SqliteConnection::connect_with(&catalog_options().filename(&path).read_only(true))
                .await?;
        let mut tx = db.begin().await?;
        sqlx::query("SELECT id FROM library")
            .fetch_one(&mut *tx)
            .await?;
        let bytes = tx.serialize(None).await?;
        publish_catalog(destination, &bytes)?;
        if let Err(error) = copy_files() {
            let _ = fs::remove_file(destination);
            let _ = tx.rollback().await;
            let _ = db.close().await;
            return Err(error.into());
        }
        tx.commit().await?;
        db.close().await?;
        Ok(())
    }

    /// Materialize a managed preview layout without migrating or write-locking the catalog on disk.
    pub async fn materialize_managed_preview_at(
        path: &Path,
        id: Uuid,
        destination: &Path,
    ) -> Result<Option<PathBuf>, Error> {
        let mut catalog = Self::open_catalog(path, true).await?;
        let materialized = catalog.materialize_managed_preview(id, destination).await;
        let closed = catalog.close().await;
        let path = materialized?;
        closed?;
        Ok(path)
    }

    /// Search without migrating the database on disk.
    pub async fn find_at(path: &Path, needle: &str) -> Result<Vec<Asset>, Error> {
        let mut catalog = Self::open_catalog(path, true).await?;
        let rows = catalog.find(needle).await?;
        catalog.close().await?;
        Ok(rows)
    }

    /// Read extracted native and OCR text for one asset without migrating or writing the catalog.
    pub async fn asset_text_at(path: &Path, asset: Uuid) -> Result<AssetText, Error> {
        let mut catalog = Self::open_catalog(path, true).await?;
        let text = catalog.asset_text(asset).await;
        let closed = catalog.close().await;
        let text = text?;
        closed?;
        Ok(text)
    }

    /// Read point comments without migrating the database on disk.
    pub async fn point_comments_at(path: &Path, asset: Uuid) -> Result<Vec<PointComment>, Error> {
        let mut catalog = Self::open_catalog(path, true).await?;
        let comments = catalog.point_comments(asset).await?;
        catalog.close().await?;
        Ok(comments)
    }
}

/// Capability-pinned root directory (e.g. MCP `--automation-read-root` /
/// `--automation-write-root`). Holds a live directory handle so catalogs inside this root
/// are opened via no-follow traversal rooted at the authorized directory handle rather than
/// re-resolving ambient pathnames after authorization.
pub struct CatalogRootPin {
    path: PathBuf,
    dir: fs::File,
}

impl CatalogRootPin {
    /// Canonicalize an existing root directory and open a live handle to it.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let canon = fs::canonicalize(path)?;
        let dir =
            cap_primitives::fs::open_ambient_dir(&canon, cap_primitives::ambient_authority())?;
        if !dir.metadata()?.is_dir() {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Expected an authorized root directory",
            )));
        }
        Ok(Self { path: canon, dir })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Open a regular file inside this pinned root without resolving paths outside it.
    pub fn open_read_file(&self, target: &Path) -> Result<fs::File, Error> {
        let relative = target.strip_prefix(&self.path).map_err(|_| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "File is outside the authorized root",
            )
        })?;
        let file = cap_primitives::fs::open(&self.dir, relative, &local_file::cap_read_options())?;
        if !file.metadata()?.is_file() {
            return Err(Error::NotARegularFile);
        }
        Ok(file)
    }

    /// Exclusively create a collision-safe new file inside this pinned directory handle using
    /// `create_new` + no-follow semantics, copy `src` into it, and return `(full_path, file_name)`.
    /// Also verifies that `full_path` still resolves to the newly created file (protecting
    /// against concurrent directory rename); if not, cleans up through `self.dir` and errors.
    pub fn copy_unique_file_from(
        &self,
        src: &Path,
        desired_name: Option<&str>,
    ) -> Result<(PathBuf, String), Error> {
        let fallback = src.file_name().and_then(|n| n.to_str()).unwrap_or("asset");
        let raw_name = desired_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback);
        let safe_name = Path::new(raw_name)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty() && *s != "." && *s != "..")
            .unwrap_or(fallback);

        let path_obj = Path::new(safe_name);
        let stem = path_obj
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("asset");
        let ext = path_obj.extension().and_then(|e| e.to_str());

        let mut opts = cap_primitives::fs::OpenOptions::new();
        opts.write(true).create_new(true);

        let mut reader = fs::File::open(src)?;
        for attempt in 1..10_000u32 {
            let candidate_name = if attempt == 1 {
                safe_name.to_owned()
            } else {
                match ext {
                    Some(ext) if !ext.is_empty() => format!("{stem} ({attempt}).{ext}"),
                    _ => format!("{stem} ({attempt})"),
                }
            };
            match cap_primitives::fs::open(&self.dir, Path::new(&candidate_name), &opts) {
                Ok(mut dest_file) => {
                    if let Err(err) =
                        io::copy(&mut reader, &mut dest_file).and_then(|_| dest_file.sync_all())
                    {
                        drop(dest_file);
                        let _ =
                            cap_primitives::fs::remove_file(&self.dir, Path::new(&candidate_name));
                        return Err(Error::Io(err));
                    }
                    let full_path = self.path.join(&candidate_name);
                    let handle_meta = dest_file.metadata()?;
                    let path_ok = fs::symlink_metadata(&full_path).ok().is_some_and(|pm| {
                        if !pm.is_file() {
                            return false;
                        }
                        #[cfg(unix)]
                        {
                            pm.dev() == handle_meta.dev() && pm.ino() == handle_meta.ino()
                        }
                        #[cfg(not(unix))]
                        {
                            pm.len() == handle_meta.len()
                        }
                    });
                    drop(dest_file);
                    if !path_ok {
                        let _ =
                            cap_primitives::fs::remove_file(&self.dir, Path::new(&candidate_name));
                        return Err(Error::Io(io::Error::other(
                            "Destination directory moved or changed during file copy",
                        )));
                    }
                    return Ok((full_path, candidate_name));
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(Error::Io(err)),
            }
        }
        Err(Error::Io(io::Error::other(format!(
            "Could not reserve a unique filename for `{safe_name}` in {}",
            self.path.display()
        ))))
    }

    /// Remove a file directly through this pinned directory handle.
    pub fn remove_pinned_file(&self, file_name: &str) -> Result<(), Error> {
        cap_primitives::fs::remove_file(&self.dir, Path::new(file_name))?;
        Ok(())
    }

    /// Pin a catalog file inside this authorized root by traversing every relative path component
    /// from `self.dir` without following symlinks, preventing symlink-swap escapes on all
    /// platforms (Linux, macOS, and Windows).
    pub fn capture_catalog(&self, target: &Path) -> Result<CatalogFilePin, Error> {
        let rel = target.strip_prefix(&self.path).map_err(|_| {
            Error::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Access denied: catalog path is outside the authorized root",
            ))
        })?;
        let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
        for component in rel.components() {
            match component {
                std::path::Component::Normal(part) => parts.push(part),
                _ => {
                    return Err(Error::Io(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "Access denied: catalog path contains non-normal components",
                    )));
                }
            }
        }
        let Some((file_name, parent_dirs)) = parts.split_last() else {
            return Err(Error::NotARegularFile);
        };
        let mut current_dir: Option<fs::File> = None;
        for dir_part in parent_dirs {
            let parent_ref = current_dir.as_ref().unwrap_or(&self.dir);
            let next = cap_primitives::fs::open_dir_nofollow(parent_ref, Path::new(dir_part))?;
            current_dir = Some(next);
        }
        let leaf_dir = current_dir.as_ref().unwrap_or(&self.dir);
        let leaf_name = Path::new(file_name);
        let lstat =
            cap_primitives::fs::stat(leaf_dir, leaf_name, cap_primitives::fs::FollowSymlinks::No)?;
        if !lstat.is_file() {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Access denied: catalog path must not be a symlink or non-regular file",
            )));
        }
        let options = local_file::cap_catalog_header_options();
        let handle = cap_primitives::fs::open(leaf_dir, leaf_name, &options)?;
        let full_path = database_path(&self.path.join(rel))?;
        CatalogFilePin::from_handle(full_path, handle)
    }
}

/// Identity pin for a single catalog file (used by MCP `--catalog` and root-authorized catalogs)
/// so subsequent opens verify the underlying file identity rather than trusting only a pathname.
///
/// The lifetime handle also prevents pathname replacement on Windows: it is opened with
/// `FILE_SHARE_READ | FILE_SHARE_WRITE` but without `FILE_SHARE_DELETE`, so another process
/// cannot rename or delete a file over the pinned path while the pin is alive. Unix keeps the
/// device/inode check and verifies the opened SQLite descriptor (see `verify_open_handle`).
pub struct CatalogFilePin {
    path: PathBuf,
    _handle: fs::File,
    #[cfg(unix)]
    dev_ino: (u64, u64),
}

impl CatalogFilePin {
    fn from_handle(path: PathBuf, handle: fs::File) -> Result<Self, Error> {
        let meta = handle.metadata()?;
        if !meta.is_file() {
            return Err(Error::NotARegularFile);
        }
        #[cfg(unix)]
        let dev_ino = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        Ok(Self {
            path,
            _handle: handle,
            #[cfg(unix)]
            dev_ino,
        })
    }

    /// Capture the canonical path and live file identity of an existing catalog file.
    pub fn capture(path: &Path) -> Result<Self, Error> {
        let canon = fs::canonicalize(path)?;
        let path = database_path(&canon)?;
        let parent = path.parent().ok_or(Error::NotARegularFile)?;
        let file_name = path.file_name().ok_or(Error::NotARegularFile)?;
        let parent_dir =
            cap_primitives::fs::open_ambient_dir(parent, cap_primitives::ambient_authority())?;
        let leaf_name = Path::new(file_name);
        let lstat = cap_primitives::fs::stat(
            &parent_dir,
            leaf_name,
            cap_primitives::fs::FollowSymlinks::No,
        )?;
        if !lstat.is_file() {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Access denied: catalog path must not be a symlink or non-regular file",
            )));
        }
        let options = local_file::cap_catalog_header_options();
        let handle = cap_primitives::fs::open(&parent_dir, leaf_name, &options)?;
        Self::from_handle(path, handle)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// On Linux, require that the SQLite connection actually holds an open handle to the pinned
    /// file. The pathname can be swapped between the header check and `connect_with`, so a
    /// second path lookup cannot prove which file SQLite opened. The connection keeps its main
    /// database descriptor open, so scanning `/proc/self/fd` closes that race. Other platforms
    /// return `Ok(())` and rely on the pathname check plus the pin's lifetime handle.
    fn verify_open_handle(&self, header: &fs::File) -> Result<(), Error> {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            use std::os::unix::fs::MetadataExt;
            // Exclude the header probe and the pin's own lifetime handle; either remaining
            // match must belong to the SQLite connection opened for this call.
            let excluded = [header.as_raw_fd(), self._handle.as_raw_fd()];
            let Ok(entries) = fs::read_dir("/proc/self/fd") else {
                return Ok(());
            };
            for entry in entries.flatten() {
                let Ok(fd) = entry.file_name().to_string_lossy().parse::<i32>() else {
                    continue;
                };
                if excluded.contains(&fd) {
                    continue;
                }
                let Ok(meta) = fs::metadata(entry.path()) else {
                    continue;
                };
                if (meta.dev(), meta.ino()) == self.dev_ino {
                    return Ok(());
                }
            }
            Err(Error::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Access denied: opened catalog is not the pinned --catalog file",
            )))
        }
        #[cfg(not(target_os = "linux"))]
        {
            // macOS/Windows rely on the pathname check and the pin's lifetime handle; their
            // descriptor tables are not enumerable with the standard library.
            let _ = header;
            Ok(())
        }
    }

    fn verify_connected(&self, header: &fs::File) -> Result<(), Error> {
        self.verify_open_handle(header)?;
        let post = local_file::open_catalog_header(&self.path)?;
        self.verify_file(&post)
    }

    fn verify_file(&self, file: &fs::File) -> Result<(), Error> {
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(Error::NotARegularFile);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (meta.dev(), meta.ino()) != self.dev_ino {
                return Err(Error::Io(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Access denied: catalog file identity no longer matches pinned --catalog",
                )));
            }
        }
        #[cfg(not(unix))]
        {
            let resolved = fs::canonicalize(&self.path)?;
            if resolved != self.path {
                return Err(Error::Io(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Access denied: catalog path no longer resolves to pinned --catalog",
                )));
            }
        }
        Ok(())
    }
}

impl Catalog {
    /// Open a pinned catalog for writing, verifying its underlying file identity before and
    /// after opening the SQLite connection.
    pub async fn open_pinned(pin: &CatalogFilePin) -> Result<Self, Error> {
        Self::open_catalog_inner(&pin.path, Some(pin), false).await
    }

    /// Open a pinned catalog read-only, verifying its underlying file identity before and
    /// after opening the SQLite connection.
    pub async fn open_read_only_pinned(pin: &CatalogFilePin) -> Result<Self, Error> {
        Self::open_catalog_inner(&pin.path, Some(pin), true).await
    }

    /// Replay a hot rollback journal through a writable connection without running schema
    /// migrations, so a later read-only preflight can succeed.
    pub async fn recover_hot_journal_pinned(pin: &CatalogFilePin) -> Result<(), Error> {
        let path = pin.path();
        let mut header = local_file::open_catalog_header(path)?;
        pin.verify_file(&header)?;
        check_header_file(&mut header)?;
        let mut db = SqliteConnection::connect_with(&catalog_options().filename(path)).await?;
        // Verify that SQLite opened the pinned file before replaying any hot journal.
        if let Err(err) = pin.verify_connected(&header) {
            let _ = db.close().await;
            return Err(err);
        }
        let recovery = sqlx::query("SELECT id FROM library LIMIT 1")
            .fetch_optional(&mut db)
            .await;
        if let Err(err) = pin.verify_connected(&header) {
            let _ = db.close().await;
            return Err(err);
        }
        drop(header);
        let closed = db.close().await;
        recovery?;
        closed?;
        Ok(())
    }
}

impl Catalog {
    async fn open_catalog(path: &Path, read_only: bool) -> Result<Self, Error> {
        Self::open_catalog_inner(path, None, read_only).await
    }

    async fn open_catalog_inner(
        path: &Path,
        pin: Option<&CatalogFilePin>,
        read_only: bool,
    ) -> Result<Self, Error> {
        let path = if let Some(pin) = pin {
            pin.path.clone()
        } else {
            database_path(path)?
        };
        // Reject unrelated SQLite databases (and swapped pinned files) before SQLite can
        // recover a journal or read/write the file.
        let mut header_file = local_file::open_catalog_header(&path)?;
        if let Some(pin) = pin {
            pin.verify_file(&header_file)?;
        }
        check_header_file(&mut header_file)?;
        let mut db =
            SqliteConnection::connect_with(&catalog_options().filename(&path).read_only(read_only))
                .await?;
        // Prove SQLite opened the pinned inode before reading page 1 or replaying any journal.
        if let Some(pin) = pin
            && let Err(err) = pin.verify_connected(&header_file)
        {
            let _ = db.close().await;
            return Err(err);
        }
        let application_id: u32 = sqlx::query_scalar("PRAGMA application_id")
            .fetch_one(&mut db)
            .await?;
        drop(header_file);
        let schema: u32 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut db)
            .await?;
        check_version(application_id, schema)?;
        let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&mut db)
            .await?;
        if journal != "delete" {
            return Err(Error::UnexpectedJournal(journal));
        }
        if schema < SCHEMA_VERSION {
            if read_only {
                let bytes = db.serialize(None).await?;
                db.close().await?;
                db = SqliteConnection::connect_with(
                    &catalog_options().filename(":memory:").in_memory(true),
                )
                .await?;
                db.deserialize(None, bytes, false).await?;
            }
            // Rebuilding the parent table must not fire the asset deletion cascades.
            sqlx::query("PRAGMA foreign_keys = OFF")
                .execute(&mut db)
                .await?;
            let mut transaction = db.begin_with("BEGIN IMMEDIATE").await?;
            // Another process may have upgraded the catalog while we waited for the lock.
            let current = sqlx::query_scalar("PRAGMA user_version")
                .fetch_one(&mut *transaction)
                .await?;
            check_version(application_id, current)?;
            apply_migrations(&mut transaction, current).await?;
            Self::read_library(&mut transaction).await?;
            transaction.commit().await?;
            sqlx::query("PRAGMA foreign_keys = ON")
                .execute(&mut db)
                .await?;
        }
        let library = Self::read_library(&mut db).await?;
        let managed_root = (library.kind == LibraryKind::Managed)
            .then(|| managed::package_root(&path))
            .transpose()?;
        let library_format_version: u32 =
            sqlx::query_scalar("SELECT version FROM library_format WHERE singleton = 1")
                .fetch_one(&mut db)
                .await?;
        if library_format_version != LIBRARY_FORMAT_VERSION
            && !(library.kind == LibraryKind::Managed
                && library_format_version == CONTENT_LIBRARY_FORMAT)
        {
            return Err(Error::UnsupportedLibraryFormat(library_format_version));
        }
        Ok(Self {
            library_format_version,
            path,
            db,
            library,
            managed_root,
        })
    }

    /// Version of the Linked or Managed library layout, independent of SQLite's schema.
    pub fn library_format_version(&self) -> u32 {
        self.library_format_version
    }

    pub fn library(&self) -> &Library {
        &self.library
    }

    pub async fn point_comments(&mut self, asset: Uuid) -> Result<Vec<PointComment>, Error> {
        sqlx::query(
            "SELECT id, x, y, body, timestamp_ms \
             FROM asset_comment \
             WHERE asset_id = ? \
             ORDER BY timestamp_ms IS NULL, timestamp_ms ASC, id ASC",
        )
        .bind(asset.as_bytes().as_slice())
        .try_map(|row: sqlx::sqlite::SqliteRow| {
            let raw_ts: Option<i64> = row.try_get("timestamp_ms")?;
            let timestamp_ms = raw_ts
                .map(|value| {
                    u64::try_from(value)
                        .map_err(|_| sqlx::Error::Decode("negative comment timestamp_ms".into()))
                })
                .transpose()?;
            Ok(PointComment {
                id: row.try_get("id")?,
                point: [row.try_get("x")?, row.try_get("y")?],
                body: row.try_get("body")?,
                timestamp_ms,
            })
        })
        .fetch_all(&mut self.db)
        .await
        .map_err(Error::from)
    }

    pub async fn add_point_comment(
        &mut self,
        asset: Uuid,
        point: [f64; 2],
        body: &str,
    ) -> Result<PointComment, Error> {
        self.add_comment_with_timestamp(asset, point, body, None)
            .await
    }

    pub async fn add_timed_comment(
        &mut self,
        asset: Uuid,
        timestamp_ms: u64,
        body: &str,
    ) -> Result<PointComment, Error> {
        self.add_comment_with_timestamp(asset, [0.5, 0.5], body, Some(timestamp_ms))
            .await
    }

    pub async fn add_comment_with_timestamp(
        &mut self,
        asset: Uuid,
        point: [f64; 2],
        body: &str,
        timestamp_ms: Option<u64>,
    ) -> Result<PointComment, Error> {
        let body = comment_text(body)?;
        validate_comment_point(point)?;
        let db_ts = validate_comment_timestamp(timestamp_ms)?;
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        // Drain RETURNING through statement completion before committing with FTS sync.
        let id = sqlx::query_scalar(
            "INSERT INTO asset_comment (asset_id, x, y, body, timestamp_ms) \
             VALUES (?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(asset.as_bytes().as_slice())
        .bind(point[0])
        .bind(point[1])
        .bind(body)
        .bind(db_ts)
        .fetch_all(&mut *tx)
        .await?
        .pop()
        .ok_or(Error::InvalidRecord("new comment"))?;
        phase1::sync_fts_asset(&mut tx, asset).await?;
        tx.commit().await?;
        Ok(PointComment {
            id,
            point,
            body: body.to_owned(),
            timestamp_ms,
        })
    }

    pub async fn edit_point_comment(
        &mut self,
        asset: Uuid,
        id: i64,
        body: &str,
    ) -> Result<PointComment, Error> {
        let body = comment_text(body)?;
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let (x, y, raw_ts): (f64, f64, Option<i64>) = sqlx::query_as(
            "UPDATE asset_comment SET body = ? WHERE asset_id = ? AND id = ? \
             RETURNING x, y, timestamp_ms",
        )
        .bind(body)
        .bind(asset.as_bytes().as_slice())
        .bind(id)
        .fetch_all(&mut *tx)
        .await?
        .pop()
        .ok_or(Error::CommentMissing)?;
        phase1::sync_fts_asset(&mut tx, asset).await?;
        tx.commit().await?;
        let timestamp_ms = decode_comment_timestamp(raw_ts)?;
        Ok(PointComment {
            id,
            point: [x, y],
            body: body.to_owned(),
            timestamp_ms,
        })
    }

    pub async fn move_point_comment(
        &mut self,
        asset: Uuid,
        id: i64,
        point: [f64; 2],
    ) -> Result<PointComment, Error> {
        validate_comment_point(point)?;
        let (body, raw_ts): (String, Option<i64>) = sqlx::query_as(
            "UPDATE asset_comment SET x = ?, y = ? WHERE asset_id = ? AND id = ? \
             RETURNING body, timestamp_ms",
        )
        .bind(point[0])
        .bind(point[1])
        .bind(asset.as_bytes().as_slice())
        .bind(id)
        .fetch_all(&mut self.db)
        .await?
        .pop()
        .ok_or(Error::CommentMissing)?;
        let timestamp_ms = decode_comment_timestamp(raw_ts)?;
        Ok(PointComment {
            id,
            point,
            body,
            timestamp_ms,
        })
    }

    pub async fn update_comment_timestamp(
        &mut self,
        asset: Uuid,
        id: i64,
        timestamp_ms: Option<u64>,
    ) -> Result<PointComment, Error> {
        let db_ts = validate_comment_timestamp(timestamp_ms)?;
        let (x, y, body): (f64, f64, String) = sqlx::query_as(
            "UPDATE asset_comment SET timestamp_ms = ? WHERE asset_id = ? AND id = ? \
             RETURNING x, y, body",
        )
        .bind(db_ts)
        .bind(asset.as_bytes().as_slice())
        .bind(id)
        .fetch_all(&mut self.db)
        .await?
        .pop()
        .ok_or(Error::CommentMissing)?;
        Ok(PointComment {
            id,
            point: [x, y],
            body,
            timestamp_ms,
        })
    }

    pub async fn delete_point_comment(&mut self, asset: Uuid, id: i64) -> Result<(), Error> {
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let deleted = sqlx::query("DELETE FROM asset_comment WHERE asset_id = ? AND id = ?")
            .bind(asset.as_bytes().as_slice())
            .bind(id)
            .execute(&mut *tx)
            .await?;
        if deleted.rows_affected() == 0 {
            return Err(Error::CommentMissing);
        }
        phase1::sync_fts_asset(&mut tx, asset).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn set_library_appearance(&mut self, appearance: Appearance) -> Result<(), Error> {
        let result = sqlx::query("UPDATE library SET icon = ?, color = ? WHERE singleton = 1")
            .bind(&appearance.icon)
            .bind(appearance.color.as_deref())
            .execute(&mut self.db)
            .await?;
        if result.rows_affected() == 0 {
            return Err(Error::InvalidRecord("library"));
        }
        self.library.appearance = appearance;
        Ok(())
    }

    /// Reads originals with blocking file I/O. A graphical caller should run this off its UI thread.
    pub async fn add(&mut self, paths: &[PathBuf]) -> Result<Vec<Added>, Error> {
        self.add_to_category(paths, None).await
    }

    pub async fn add_to_category(
        &mut self,
        paths: &[PathBuf],
        category: Option<Uuid>,
    ) -> Result<Vec<Added>, Error> {
        self.add_to_category_tracking_originals(paths, category)
            .await
            .map(|(outcomes, _)| outcomes)
    }

    /// Import files and return the originals of newly committed managed copies.
    pub async fn add_to_category_tracking_originals(
        &mut self,
        paths: &[PathBuf],
        category: Option<Uuid>,
    ) -> Result<(Vec<Added>, VerifiedOriginals), Error> {
        enum Candidate {
            Existing(PathBuf),
            New(Asset, PathBuf, Result<Vec<PathBuf>, Error>),
            Rejected { path: PathBuf, error: Error },
        }

        let mut candidates = Vec::with_capacity(paths.len());
        let is_linked = self.managed_root.is_none();
        for path in paths {
            let resolved = match resolve_file(path) {
                Ok(resolved) => resolved,
                Err(error) => {
                    candidates.push(Candidate::Rejected {
                        path: path.clone(),
                        error,
                    });
                    continue;
                }
            };
            if find_path(&mut self.db, &resolved, self.managed_root.as_deref())
                .await?
                .is_some()
            {
                candidates.push(Candidate::Existing(resolved));
                continue;
            }
            let inspected = inspect_file(resolved);
            candidates.push(match inspected {
                Ok(asset) => {
                    // Run linked dependency discovery outside BEGIN IMMEDIATE so DWG workers
                    // and disk reads never hold the SQLite write lock.
                    let missing = if is_linked {
                        managed_resources::missing_for_linked(&asset)
                    } else {
                        Ok(Vec::new())
                    };
                    Candidate::New(asset, path.clone(), missing)
                }
                Err(error) => Candidate::Rejected {
                    path: path.clone(),
                    error,
                },
            });
        }

        sqlx::query("PRAGMA synchronous = EXTRA")
            .execute(&mut self.db)
            .await?;
        let outcome = async {
            let mut transaction = self.db.begin_with("BEGIN IMMEDIATE").await?;
            managed::ensure_kind(&mut transaction, self.library.kind).await?;
            let mut published = Vec::new();
            let mut staged_originals = Vec::new();
            let mut created_blobs = Vec::new();
            let mut originals = VerifiedOriginals::default();
            let result = async {
            let mut outcomes = Vec::with_capacity(candidates.len());
            for candidate in candidates {
                outcomes.push(match candidate {
                    Candidate::Existing(path) => {
                        match find_path(&mut transaction, &path, self.managed_root.as_deref())
                            .await?
                        {
                            Some(current) => Added::Existing(current),
                            None => Added::Rejected {
                                path,
                                error: io::Error::other(
                                    "The catalog entry changed during import. Try again",
                                )
                                .into(),
                            },
                        }
                    }
                    Candidate::Rejected { path, error } => Added::Rejected { path, error },
                    Candidate::New(mut asset, original, linked_missing) => {
                        if let Some(current) =
                            find_path(&mut transaction, &asset.path, self.managed_root.as_deref())
                                .await?
                        {
                            outcomes.push(Added::Existing(current));
                            continue;
                        }
                        let mut managed_copy = None;
                        if let Some(root) = &self.managed_root {
                            match managed::copy_original(root, &asset) {
                                Ok(copy) => {
                                    if copy.created {
                                        published.push((asset.id, copy.path.clone()));
                                    }
                                    asset.path = copy.path.clone();
                                    managed_copy = Some(copy);
                                }
                                Err(error) => {
                                    outcomes.push(Added::Rejected {
                                        path: asset.path,
                                        error,
                                    });
                                    continue;
                                }
                            }
                        }
                        let inserted = sqlx::query(
                        "INSERT INTO asset VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(path) DO NOTHING",
                    )
                    .bind(asset.id.as_bytes().as_slice())
                    .bind(
                        match (&self.managed_root, &managed_copy) {
                            (Some(root), Some(copy)) => managed::catalog_location(root, &asset, copy)?,
                            _ => local_file::encode_path(&asset.path),
                        },
                    )
                    .bind(&asset.display_name)
                    .bind(asset.format.as_str())
                    .bind(asset.sha256_at_import.as_slice())
                    .bind(asset.imported_at_unix_ms)
                    .execute(&mut *transaction)
                    .await?
                    .rows_affected();
                        if inserted == 1 {
                            if let (Some(root), Some(copy)) = (&self.managed_root, managed_copy) {
                                managed_content::register(&mut transaction, root, &asset, &copy, &mut created_blobs).await?;
                                managed_content::mark_content_layout(&mut transaction).await?;
                                if copy.created {
                                    staged_originals.push(copy.path.clone());
                                }
                                managed::use_shared_primary(root, &mut asset, &copy);
                                let relative = asset
                                    .path
                                    .strip_prefix(root)
                                    .map_err(|_| Error::InvalidRecord("managed path"))?;
                                originals.record(
                                    original,
                                    relative.to_path_buf(),
                                    asset.sha256_at_import,
                                    asset.format,
                                    copy,
                                );
                            } else {
                                match linked_missing {
                                    Ok(paths) => originals.warn_missing(&original, &paths, false),
                                    Err(error) => originals.warn_discovery(&original, &error),
                                }
                            }
                            Added::Imported(asset)
                        } else {
                            let existing = find_path(
                                &mut transaction,
                                &asset.path,
                                self.managed_root.as_deref(),
                            )
                            .await?
                            .ok_or(Error::InvalidRecord("conflicting asset"))?;
                            Added::Existing(existing)
                        }
                    }
                });
            }
            if let Some(category) = category {
                for outcome in &outcomes {
                    let asset = match outcome {
                        Added::Imported(asset) | Added::Existing(asset) => asset,
                        Added::Rejected { .. } => continue,
                    };
                    sqlx::query("INSERT INTO folder_asset VALUES (?, ?) ON CONFLICT DO NOTHING")
                        .bind(category.as_bytes().as_slice())
                        .bind(asset.id.as_bytes().as_slice())
                        .execute(&mut *transaction)
                        .await?;
                }
            }
            for outcome in &outcomes {
                if let Added::Imported(asset) = outcome {
                    phase1::sync_fts_asset(&mut transaction, asset.id).await?;
                }
            }
            Ok::<_, Error>(outcomes)
        }
        .await;
        let result = match result {
            Ok(outcomes) => transaction
                .commit()
                .await
                .map(|()| outcomes)
                .map_err(Error::from),
            Err(error) => {
                let _ = transaction.rollback().await;
                Err(error)
            }
        };
        if result.is_err() && (!published.is_empty() || !created_blobs.is_empty()) {
            // A failed commit can have an ambiguous outcome. Check under the write lock
            // before removing anything that this import published.
            if let Some(root) = self.managed_root.as_deref()
                && let Ok(mut snapshot) = self.db.begin_with("BEGIN IMMEDIATE").await
            {
                for (id, path) in &published {
                    let exists: bool =
                        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM asset WHERE id = ?)")
                            .bind(id.as_bytes().as_slice())
                            .fetch_one(&mut *snapshot)
                            .await
                            .unwrap_or(true);
                    if !exists {
                        let _ = managed::discard_original(root, path);
                    }
                }
                managed_content::cleanup_unreferenced_blobs(&mut snapshot, root, &created_blobs)
                    .await;
                let _ = snapshot.commit().await;
            }
        }
        result.map(|outcomes| {
            if let Some(root) = &self.managed_root {
                for path in staged_originals {
                    let _ = managed::discard_original(root, &path);
                }
                if outcomes
                    .iter()
                    .any(|outcome| matches!(outcome, Added::Imported(_)))
                {
                    self.library_format_version = CONTENT_LIBRARY_FORMAT;
                    let _ = managed_content::prune_empty_originals(root);
                }
            }
            (outcomes, originals)
        })
        }
        .await;
        let _ = sqlx::query("PRAGMA synchronous = FULL")
            .execute(&mut self.db)
            .await;
        outcome
    }

    pub async fn categories(&mut self) -> Result<Vec<Category>, Error> {
        Self::read_categories(&mut self.db).await
    }

    async fn read_categories(db: &mut SqliteConnection) -> Result<Vec<Category>, Error> {
        let rows = sqlx::query(
            "SELECT id, parent_id, name, icon, color, sort_order
             FROM folder
             ORDER BY sort_order ASC, name COLLATE NOCASE ASC, id ASC",
        )
        .fetch_all(db)
        .await?;
        rows.iter()
            .map(|row| {
                let parent: Option<Vec<u8>> = row.try_get("parent_id")?;
                Ok(Category {
                    id: read_id(row)?,
                    parent: parent
                        .map(|bytes| Uuid::from_slice(&bytes))
                        .transpose()
                        .map_err(|_| Error::InvalidRecord("parent category"))?,
                    name: row.try_get("name")?,
                    appearance: CategoryAppearance {
                        icon: row.try_get("icon")?,
                        color: row.try_get("color")?,
                    },
                    sort_order: row.try_get("sort_order")?,
                })
            })
            .collect()
    }

    pub async fn create_category(
        &mut self,
        parent: Option<Uuid>,
        name: &str,
    ) -> Result<Uuid, Error> {
        self.create_category_with_appearance(parent, name, &CategoryAppearance::default())
            .await
    }

    pub async fn create_category_with_appearance(
        &mut self,
        parent: Option<Uuid>,
        name: &str,
        appearance: &CategoryAppearance,
    ) -> Result<Uuid, Error> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::EmptyCategoryName);
        }
        let id = Uuid::new_v4();
        let next_order: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(sort_order) + 1, 0) FROM folder WHERE parent_id IS ?",
        )
        .bind(parent.as_ref().map(|value| value.as_bytes().as_slice()))
        .fetch_one(&mut self.db)
        .await?;
        let result = sqlx::query(
            "INSERT INTO folder (id, parent_id, name, icon, color, sort_order)
             VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
        )
        .bind(id.as_bytes().as_slice())
        .bind(parent.as_ref().map(|value| value.as_bytes().as_slice()))
        .bind(name)
        .bind(&appearance.icon)
        .bind(appearance.color.as_deref())
        .bind(next_order)
        .execute(&mut self.db)
        .await?;
        if result.rows_affected() == 0 {
            return Err(Error::CategoryNameExists);
        }
        Ok(id)
    }

    /// Reorders a category among its siblings and/or reparents it under `new_parent`
    /// (`None` for top-level root). Works identically on Linked and Managed libraries.
    pub async fn move_category(
        &mut self,
        id: Uuid,
        new_parent: Option<Uuid>,
        new_index: Option<usize>,
    ) -> Result<(), Error> {
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let categories = Self::read_categories(&mut tx).await?;
        let Some(current) = categories.iter().find(|c| c.id == id) else {
            return Err(Error::CategoryMissing);
        };
        let old_parent = current.parent;
        let current_name = current.name.clone();

        if let Some(target_parent) = new_parent {
            if target_parent == id {
                return Err(Error::InvalidCategoryParent);
            }
            if !categories.iter().any(|c| c.id == target_parent) {
                return Err(Error::CategoryMissing);
            }
            // Reject cycles: walk up from target_parent to ensure we never reach `id`.
            let parent_map: HashMap<Uuid, Option<Uuid>> =
                categories.iter().map(|c| (c.id, c.parent)).collect();
            let mut cursor = Some(target_parent);
            let mut seen = HashSet::new();
            while let Some(node) = cursor {
                if node == id {
                    return Err(Error::InvalidCategoryParent);
                }
                if !seen.insert(node) {
                    break;
                }
                cursor = parent_map.get(&node).copied().flatten();
            }
        }

        if new_parent != old_parent {
            let duplicate = categories
                .iter()
                .any(|c| c.id != id && c.parent == new_parent && c.name == current_name);
            if duplicate {
                return Err(Error::CategoryNameExists);
            }
            sqlx::query("UPDATE folder SET parent_id = ? WHERE id = ?")
                .bind(new_parent.as_ref().map(|value| value.as_bytes().as_slice()))
                .bind(id.as_bytes().as_slice())
                .execute(&mut *tx)
                .await?;
        }

        let mut target_siblings: Vec<Uuid> = categories
            .iter()
            .filter(|c| c.parent == new_parent && c.id != id)
            .map(|c| c.id)
            .collect();
        let insert_at = new_index
            .unwrap_or(target_siblings.len())
            .min(target_siblings.len());
        target_siblings.insert(insert_at, id);

        for (order, sibling_id) in target_siblings.iter().enumerate() {
            sqlx::query("UPDATE folder SET sort_order = ? WHERE id = ?")
                .bind(order as i64)
                .bind(sibling_id.as_bytes().as_slice())
                .execute(&mut *tx)
                .await?;
        }

        if new_parent != old_parent {
            let old_siblings: Vec<Uuid> = categories
                .iter()
                .filter(|c| c.parent == old_parent && c.id != id)
                .map(|c| c.id)
                .collect();
            for (order, sibling_id) in old_siblings.iter().enumerate() {
                sqlx::query("UPDATE folder SET sort_order = ? WHERE id = ?")
                    .bind(order as i64)
                    .bind(sibling_id.as_bytes().as_slice())
                    .execute(&mut *tx)
                    .await?;
            }
        }

        tx.commit().await?;
        Ok(())
    }

    pub async fn set_category_appearance(
        &mut self,
        id: Uuid,
        appearance: &CategoryAppearance,
    ) -> Result<(), Error> {
        let result = sqlx::query("UPDATE folder SET icon = ?, color = ? WHERE id = ?")
            .bind(&appearance.icon)
            .bind(appearance.color.as_deref())
            .bind(id.as_bytes().as_slice())
            .execute(&mut self.db)
            .await?;
        if result.rows_affected() == 0 {
            return Err(Error::CategoryMissing);
        }
        Ok(())
    }

    pub async fn delete_category(&mut self, id: Uuid) -> Result<(), Error> {
        let result = sqlx::query("DELETE FROM folder WHERE id = ?")
            .bind(id.as_bytes().as_slice())
            .execute(&mut self.db)
            .await?;
        if result.rows_affected() == 0 {
            return Err(Error::CategoryMissing);
        }
        Ok(())
    }

    pub async fn set_favorite(&mut self, id: Uuid, value: bool) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO asset_state (asset_id, favorite) VALUES (?, ?)
                     ON CONFLICT(asset_id) DO UPDATE SET favorite = excluded.favorite",
        )
        .bind(id.as_bytes().as_slice())
        .bind(value)
        .execute(&mut self.db)
        .await?;
        Ok(())
    }

    pub async fn set_trashed(&mut self, id: Uuid, value: bool) -> Result<(), Error> {
        let mut transaction = self.db.begin_with("BEGIN IMMEDIATE").await?;
        managed::ensure_kind(&mut transaction, self.library.kind).await?;
        if !value && let Some(root) = &self.managed_root {
            let row = sqlx::query("SELECT * FROM asset WHERE id = ?")
                .bind(id.as_bytes().as_slice())
                .fetch_optional(&mut *transaction)
                .await?;
            if let Some(row) = row {
                // A missing managed file may already be in the system trash even if
                // the database commit failed. Preserve the trashed row for purge retry.
                let path = read_asset(&row, Some(root))?.path;
                match path.symlink_metadata() {
                    Ok(metadata) if metadata.is_file() && path.canonicalize()? == path => {}
                    Ok(_) => return Err(Error::InvalidRecord("managed original location")),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        return Err(io::Error::other(
                            "The managed original is missing and cannot be restored",
                        )
                        .into());
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
        sqlx::query(
            "INSERT INTO asset_state (asset_id, trashed) VALUES (?, ?)
                     ON CONFLICT(asset_id) DO UPDATE SET trashed = excluded.trashed",
        )
        .bind(id.as_bytes().as_slice())
        .bind(value)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }

    /// Purge all trashed entries. Managed files must first be accepted by the system trash.
    /// Missing managed files can be purged on retry if they were moved before a failed commit.
    pub async fn empty_trash(
        &mut self,
        mut system_trash: impl FnMut(&Path) -> io::Result<()>,
    ) -> Result<EmptyTrash, Error> {
        sqlx::query("PRAGMA synchronous = EXTRA")
            .execute(&mut self.db)
            .await?;
        let outcome = async {
            let mut transaction = self.db.begin_with("BEGIN IMMEDIATE").await?;
            managed::ensure_kind(&mut transaction, self.library.kind).await?;
            let mut outcome = EmptyTrash::default();

            if let Some(root) = &self.managed_root {
                let rows = sqlx::query(
                    "SELECT asset.* FROM asset JOIN asset_state ON asset.id = asset_state.asset_id
                     WHERE trashed = 1 ORDER BY asset.path",
                )
                .fetch_all(&mut *transaction)
                .await?;
                // Validate every record before making filesystem changes.
                let assets = rows
                    .iter()
                    .map(|row| read_asset(row, Some(root)))
                    .collect::<Result<Vec<_>, _>>()?;
                for asset in assets {
                    if !asset.path.starts_with(root.join("content"))
                        && let Err(error) =
                            managed::trash_original(root, &asset.path, &mut system_trash)
                    {
                        outcome.failures.push((asset.path, error));
                        continue;
                    }
                    let deleted_rowids: Vec<i64> =
                        sqlx::query_scalar("DELETE FROM asset WHERE id = ? RETURNING rowid")
                            .bind(asset.id.as_bytes().as_slice())
                            .fetch_all(&mut *transaction)
                            .await?;
                    outcome.removed += deleted_rowids.len() as u64;
                    for rowid in deleted_rowids {
                        phase1::delete_fts_asset_rowid(&mut transaction, rowid).await?;
                    }
                }
            } else {
                let trashed_rowids: Vec<i64> = sqlx::query_scalar(
                    "SELECT a.rowid FROM asset a
                     JOIN asset_state s ON s.asset_id = a.id
                     WHERE s.trashed = 1",
                )
                .fetch_all(&mut *transaction)
                .await?;
                outcome.removed = sqlx::query(
                    "DELETE FROM asset WHERE id IN (SELECT asset_id FROM asset_state WHERE trashed = 1)",
                )
                .execute(&mut *transaction)
                .await?
                .rows_affected();
                for rowid in trashed_rowids {
                    phase1::delete_fts_asset_rowid(&mut transaction, rowid).await?;
                }
            }

            transaction.commit().await?;
            Ok(outcome)
        }
        .await;
        let _ = sqlx::query("PRAGMA synchronous = FULL")
            .execute(&mut self.db)
            .await;
        outcome
    }

    pub async fn asset(&mut self, id: Uuid) -> Result<Option<(Asset, AssetState)>, Error> {
        let row = sqlx::query(
            "SELECT asset.*,
                    COALESCE(asset_state.favorite, 0) AS favorite,
                    COALESCE(asset_state.trashed, 0) AS trashed
             FROM asset
             LEFT JOIN asset_state ON asset_state.asset_id = asset.id
             WHERE asset.id = ?1",
        )
        .bind(id.as_bytes().as_slice())
        .fetch_optional(&mut self.db)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let asset = read_asset(&row, self.managed_root.as_deref())?;
        let state = AssetState {
            favorite: row.try_get("favorite")?,
            trashed: row.try_get("trashed")?,
        };
        Ok(Some((asset, state)))
    }

    pub async fn find(&mut self, needle: &str) -> Result<Vec<Asset>, Error> {
        Ok(self
            .find_in(AssetView::All, needle)
            .await?
            .into_iter()
            .map(|(asset, _)| asset)
            .collect())
    }

    /// Return non-trashed assets matching any of `formats` using the indexed `asset.format` column.
    pub async fn find_by_formats(&mut self, formats: &[Format]) -> Result<Vec<Asset>, Error> {
        if formats.is_empty() {
            return Ok(Vec::new());
        }
        let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT asset.* FROM asset
             LEFT JOIN asset_state ON asset.id = asset_state.asset_id
             WHERE COALESCE(asset_state.trashed, 0) = 0 AND asset.format IN (",
        );
        let mut separated = query.separated(", ");
        for format in formats {
            separated.push_bind(format.as_str());
        }
        query.push(") ORDER BY asset.display_name, asset.path");
        let rows = query.build().fetch_all(&mut self.db).await?;
        rows.iter()
            .map(|row| read_asset(row, self.managed_root.as_deref()))
            .collect()
    }

    pub async fn find_in(
        &mut self,
        view: AssetView,
        needle: &str,
    ) -> Result<Vec<(Asset, AssetState)>, Error> {
        self.find_filtered(view, needle, None, false).await
    }

    pub async fn find_filtered(
        &mut self,
        view: AssetView,
        needle: &str,
        tag: Option<&str>,
        include_subcategories: bool,
    ) -> Result<Vec<(Asset, AssetState)>, Error> {
        self.find_filtered_with_rules(view, needle, tag, include_subcategories, None)
            .await
    }

    pub async fn find_filtered_with_rules(
        &mut self,
        view: AssetView,
        needle: &str,
        tag: Option<&str>,
        include_subcategories: bool,
        rules: Option<&SmartFolderRules>,
    ) -> Result<Vec<(Asset, AssetState)>, Error> {
        let mut snapshot = self.db.begin().await?;
        managed::ensure_kind(&mut snapshot, self.library.kind).await?;
        let rows = phase1::query_assets_with_rules(
            &mut snapshot,
            self.managed_root.as_deref(),
            view,
            needle,
            tag,
            include_subcategories,
            rules,
        )
        .await?;
        snapshot.commit().await?;
        Ok(rows)
    }

    /// Read search results, categories and their memberships from one catalog snapshot.
    pub async fn browse_snapshot(
        &mut self,
        view: AssetView,
        needle: &str,
        tag: Option<&str>,
        include_subcategories: bool,
    ) -> Result<(Vec<(Asset, AssetState)>, Vec<Category>, Organization), Error> {
        self.browse_snapshot_with_rules(view, needle, tag, include_subcategories, None)
            .await
    }

    pub async fn browse_snapshot_with_rules(
        &mut self,
        view: AssetView,
        needle: &str,
        tag: Option<&str>,
        include_subcategories: bool,
        rules: Option<&SmartFolderRules>,
    ) -> Result<(Vec<(Asset, AssetState)>, Vec<Category>, Organization), Error> {
        let mut snapshot = self.db.begin().await?;
        managed::ensure_kind(&mut snapshot, self.library.kind).await?;
        let rows = phase1::query_assets_with_rules(
            &mut snapshot,
            self.managed_root.as_deref(),
            view,
            needle,
            tag,
            include_subcategories,
            rules,
        )
        .await?;
        let categories = Self::read_categories(&mut snapshot).await?;
        let organization =
            Self::read_organization(&mut snapshot, self.managed_root.as_deref()).await?;
        snapshot.commit().await?;
        Ok((rows, categories, organization))
    }

    pub async fn organization(&mut self) -> Result<Organization, Error> {
        let mut snapshot = self.db.begin().await?;
        let result = Self::read_organization(&mut snapshot, self.managed_root.as_deref()).await?;
        snapshot.commit().await?;
        Ok(result)
    }

    async fn read_organization(
        db: &mut SqliteConnection,
        _managed_root: Option<&Path>,
    ) -> Result<Organization, Error> {
        let mut result = Organization::default();
        let cutoff = Utc::now() - chrono::Duration::days(30);
        let totals = sqlx::query(
            "WITH active AS (
                 SELECT a.id, a.imported_at_unix_ms, s.favorite
                 FROM asset a LEFT JOIN asset_state s ON s.asset_id = a.id
                 WHERE COALESCE(s.trashed, 0) = 0
             )
             SELECT COUNT(*) AS total,
                COUNT(CASE WHEN imported_at_unix_ms >= ? THEN 1 END) AS recent,
                COUNT(CASE WHEN favorite = 1 THEN 1 END) AS favorites,
                COUNT(CASE WHEN NOT EXISTS (SELECT 1 FROM asset_tag t WHERE t.asset_id = active.id) THEN 1 END) AS untagged,
                (SELECT COUNT(*) FROM asset_state WHERE trashed = 1) AS trash
             FROM active",
        ).bind(cutoff.timestamp_millis()).fetch_one(&mut *db).await?;
        for (view, field) in [
            (AssetView::All, "total"),
            (AssetView::Recent, "recent"),
            (AssetView::Favorites, "favorites"),
            (AssetView::Untagged, "untagged"),
            (AssetView::Trash, "trash"),
        ] {
            result
                .counts
                .insert(view, totals.try_get::<i64, _>(field)? as u64);
        }
        let details =
            sqlx::query("SELECT asset_id AS id, rating, notes, source_url FROM asset_details")
                .fetch_all(&mut *db)
                .await?;
        for row in details {
            result.assets.insert(
                read_id(&row)?,
                AssetDetails {
                    rating: row.try_get("rating")?,
                    notes: row.try_get("notes")?,
                    source_url: row.try_get("source_url")?,
                    ..AssetDetails::default()
                },
            );
        }
        let names = sqlx::query_scalar::<_, String>("SELECT name FROM library_tag")
            .fetch_all(&mut *db)
            .await?;
        result.tags.extend(names.into_iter().map(|tag| (tag, 0)));
        let tags = sqlx::query(
            "SELECT t.asset_id AS id, tag, COALESCE(s.trashed, 0) AS trashed FROM asset_tag t
            LEFT JOIN asset_state s ON s.asset_id = t.asset_id ORDER BY tag",
        )
        .fetch_all(&mut *db)
        .await?;
        for row in tags {
            let tag: String = row.try_get("tag")?;
            let count = result.tags.entry(tag.clone()).or_default();
            *count += u64::from(!row.try_get::<bool, _>("trashed")?);
            result
                .assets
                .entry(read_id(&row)?)
                .or_default()
                .tags
                .push(tag);
        }
        let folder_rows = sqlx::query("SELECT id, parent_id FROM folder")
            .fetch_all(&mut *db)
            .await?;
        let mut folder_parents: HashMap<Uuid, Option<Uuid>> =
            HashMap::with_capacity(folder_rows.len());
        for row in folder_rows {
            let folder_id = read_id(&row)?;
            let parent: Option<Vec<u8>> = row.try_get("parent_id")?;
            let parent_id = parent
                .map(|bytes| Uuid::from_slice(&bytes))
                .transpose()
                .map_err(|_| Error::InvalidRecord("parent category"))?;
            folder_parents.insert(folder_id, parent_id);
        }
        let categories = sqlx::query(
            "SELECT f.asset_id AS id, folder_id, COALESCE(s.trashed, 0) AS trashed FROM folder_asset f
            LEFT JOIN asset_state s ON s.asset_id = f.asset_id",
        )
        .fetch_all(&mut *db)
        .await?;
        let mut category_assets: HashMap<Uuid, HashSet<Uuid>> = HashMap::new();
        for row in categories {
            let asset_id = read_id(&row)?;
            let bytes: Vec<u8> = row.try_get("folder_id")?;
            let category =
                Uuid::from_slice(&bytes).map_err(|_| Error::InvalidRecord("category ID"))?;
            if !row.try_get::<bool, _>("trashed")? {
                let mut cursor = Some(category);
                let mut visited = HashSet::new();
                while let Some(cat_id) = cursor {
                    if !visited.insert(cat_id) {
                        break;
                    }
                    category_assets.entry(cat_id).or_default().insert(asset_id);
                    cursor = folder_parents.get(&cat_id).copied().flatten();
                }
            }
            result
                .assets
                .entry(asset_id)
                .or_default()
                .categories
                .push(category);
        }
        for (cat_id, assets) in category_assets {
            result
                .counts
                .insert(AssetView::Category(cat_id), assets.len() as u64);
        }
        let color_rows = sqlx::query(
            "SELECT asset_id AS id, oklab_l, oklab_a, oklab_b, rgb_hex, weight
             FROM asset_color ORDER BY asset_id, rank ASC",
        )
        .fetch_all(&mut *db)
        .await?;
        for row in color_rows {
            let hex: String = row.try_get("rgb_hex")?;
            let rgb = palette::parse_hex_color(&hex).unwrap_or([0, 0, 0]);
            result
                .assets
                .entry(read_id(&row)?)
                .or_default()
                .colors
                .push(PaletteColor {
                    rgb,
                    hex,
                    oklab: [
                        row.try_get::<f64, _>("oklab_l")? as f32,
                        row.try_get::<f64, _>("oklab_a")? as f32,
                        row.try_get::<f64, _>("oklab_b")? as f32,
                    ],
                    weight: row.try_get::<f64, _>("weight")? as f32,
                });
        }
        let meta_rows = sqlx::query(
            "SELECT asset_id AS id, width, height, has_alpha, is_animated, is_hdr,
                    color_space, captured_at, camera_make, camera_model, lens_model,
                    artist, copyright, exif_title, exif_caption, exif_keywords,
                    font_family, font_subfamily, avg_luma, avg_cct, phash, indexed_at_unix_ms
             FROM asset_meta",
        )
        .fetch_all(&mut *db)
        .await?;
        for row in meta_rows {
            let id = read_id(&row)?;
            let meta = phase1::read_asset_meta(&row)?;
            result.assets.entry(id).or_default().meta = Some(meta);
        }
        let prov_rows = sqlx::query(
            "SELECT asset_id AS id, has_c2pa, c2pa_status, c2pa_generator, c2pa_signer,
                    c2pa_title, c2pa_assertions_json, is_ai_generated, ai_generator, ai_model,
                    ai_prompt, ai_negative_prompt, ai_seed, ai_steps, ai_cfg_scale, ai_sampler,
                    extracted_at_unix_ms
             FROM asset_provenance",
        )
        .fetch_all(&mut *db)
        .await?;
        for row in prov_rows {
            let id = read_id(&row)?;
            let prov = phase1::read_asset_provenance(&row)?;
            result.assets.entry(id).or_default().provenance = Some(prov);
        }
        let lic_rows = sqlx::query(
            "SELECT l.asset_id AS id, l.license_id, l.license_url, l.author_credit,
                    l.rights_notes, l.commercial_use, l.updated_at_unix_ms,
                    COALESCE(s.trashed, 0) AS trashed
             FROM asset_license l
             LEFT JOIN asset_state s ON s.asset_id = l.asset_id",
        )
        .fetch_all(&mut *db)
        .await?;
        for row in lic_rows {
            let id = read_id(&row)?;
            let lic = phase1::read_asset_license(&row)?;
            let trashed = row.try_get::<bool, _>("trashed")?;
            if !trashed && !lic.license_id.trim().is_empty() {
                *result.licenses.entry(lic.license_id.clone()).or_default() += 1;
            }
            result.assets.entry(id).or_default().license = lic;
        }
        // Extracted text is intentionally loaded on demand via `Catalog::asset_text`
        // instead of bulk-loading every document's text on every browse refresh.
        let tag_meta_rows = sqlx::query(
            "SELECT name, color, parent FROM library_tag ORDER BY name COLLATE NOCASE ASC",
        )
        .fetch_all(&mut *db)
        .await?;
        let mut alias_map: HashMap<String, Vec<String>> = HashMap::new();
        let alias_rows = sqlx::query("SELECT alias, tag FROM tag_alias ORDER BY alias ASC")
            .fetch_all(&mut *db)
            .await?;
        for row in alias_rows {
            let alias: String = row.try_get("alias")?;
            let tag: String = row.try_get("tag")?;
            alias_map.entry(tag).or_default().push(alias);
        }
        for row in tag_meta_rows {
            let name: String = row.try_get("name")?;
            let count = result.tags.get(&name).copied().unwrap_or(0);
            let aliases = alias_map.remove(&name).unwrap_or_default();
            result.tag_infos.insert(
                name.clone(),
                TagInfo {
                    name,
                    color: row.try_get("color")?,
                    parent: row.try_get("parent")?,
                    aliases,
                    count,
                },
            );
        }
        for (name, &count) in &result.tags {
            result
                .tag_infos
                .entry(name.clone())
                .or_insert_with(|| TagInfo {
                    name: name.clone(),
                    color: None,
                    parent: None,
                    aliases: alias_map.remove(name).unwrap_or_default(),
                    count,
                });
        }
        let sf_rows = sqlx::query(
            "SELECT id, name, icon, color, rules_json FROM smart_folder ORDER BY name COLLATE NOCASE ASC",
        )
        .fetch_all(&mut *db)
        .await?;
        for row in sf_rows {
            result.smart_folders.push(phase1::read_smart_folder(&row)?);
        }
        for sf in &result.smart_folders {
            let count = phase1::count_assets_with_rules(
                &mut *db,
                AssetView::All,
                "",
                None,
                true,
                Some(&sf.rules),
            )
            .await?;
            result.counts.insert(AssetView::SmartFolder(sf.id), count);
        }
        Ok(result)
    }

    pub async fn create_tag(&mut self, name: &str) -> Result<(), Error> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::EmptyTagName);
        }
        let result =
            sqlx::query("INSERT INTO library_tag (name) VALUES (?) ON CONFLICT DO NOTHING")
                .bind(name)
                .execute(&mut self.db)
                .await?;
        if result.rows_affected() == 0 {
            return Err(Error::TagExists);
        }
        Ok(())
    }

    pub async fn edit_metadata(
        &mut self,
        assets: &[Uuid],
        edit: &MetadataEdit,
    ) -> Result<(), Error> {
        if matches!(edit, MetadataEdit::Rating(rating) if *rating > 5) {
            return Err(Error::InvalidRating);
        }
        let mut transaction = self.db.begin_with("BEGIN IMMEDIATE").await?;
        if let MetadataEdit::Tags { add, .. } = edit {
            for tag in add
                .iter()
                .map(|tag| tag.trim())
                .filter(|tag| !tag.is_empty())
            {
                let exists: bool =
                    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM library_tag WHERE name = ?)")
                        .bind(tag)
                        .fetch_one(&mut *transaction)
                        .await?;
                if !exists {
                    return Err(Error::UnknownTag);
                }
            }
        }
        for id_uuid in assets {
            let id = id_uuid.as_bytes().as_slice();
            match edit {
                MetadataEdit::Tags { add, remove } => {
                    for tag in remove {
                        sqlx::query("DELETE FROM asset_tag WHERE asset_id = ? AND tag = ?")
                            .bind(id)
                            .bind(tag.trim())
                            .execute(&mut *transaction)
                            .await?;
                    }
                    for tag in add
                        .iter()
                        .map(|tag| tag.trim())
                        .filter(|tag| !tag.is_empty())
                    {
                        sqlx::query("INSERT INTO asset_tag VALUES (?, ?) ON CONFLICT DO NOTHING")
                            .bind(id)
                            .bind(tag)
                            .execute(&mut *transaction)
                            .await?;
                    }
                }
                MetadataEdit::Category {
                    id: category,
                    linked,
                } => {
                    let sql = if *linked {
                        "INSERT INTO folder_asset VALUES (?, ?) ON CONFLICT DO NOTHING"
                    } else {
                        "DELETE FROM folder_asset WHERE folder_id = ? AND asset_id = ?"
                    };
                    sqlx::query(sql)
                        .bind(category.as_bytes().as_slice())
                        .bind(id)
                        .execute(&mut *transaction)
                        .await?;
                }
                MetadataEdit::Rating(rating) => {
                    sqlx::query("INSERT INTO asset_details (asset_id, rating) VALUES (?, ?) ON CONFLICT(asset_id) DO UPDATE SET rating = excluded.rating")
                        .bind(id).bind(rating).execute(&mut *transaction).await?;
                }
                MetadataEdit::Notes(notes) => {
                    sqlx::query("INSERT INTO asset_details (asset_id, notes) VALUES (?, ?) ON CONFLICT(asset_id) DO UPDATE SET notes = excluded.notes")
                        .bind(id).bind(notes).execute(&mut *transaction).await?;
                }
                MetadataEdit::SourceUrl(url) => {
                    sqlx::query("INSERT INTO asset_details (asset_id, source_url) VALUES (?, ?) ON CONFLICT(asset_id) DO UPDATE SET source_url = excluded.source_url")
                        .bind(id).bind(url.trim()).execute(&mut *transaction).await?;
                }
            }
            if matches!(
                edit,
                MetadataEdit::Tags { .. } | MetadataEdit::Notes(_) | MetadataEdit::SourceUrl(_)
            ) {
                phase1::sync_fts_asset(&mut transaction, *id_uuid).await?;
            }
        }
        transaction.commit().await?;
        Ok(())
    }

    pub async fn close(self) -> Result<(), Error> {
        self.db.close().await?;
        Ok(())
    }
}

fn comment_text(body: &str) -> Result<&str, Error> {
    let body = body.trim();
    if body.is_empty() || body.contains('\0') || body.chars().count() > 4096 {
        return Err(Error::InvalidCommentText);
    }
    Ok(body)
}

fn validate_comment_point(point: [f64; 2]) -> Result<(), Error> {
    if !point.iter().all(|value| (0.0..=1.0).contains(value)) {
        return Err(Error::InvalidCommentPoint);
    }
    Ok(())
}

fn validate_comment_timestamp(timestamp_ms: Option<u64>) -> Result<Option<i64>, Error> {
    timestamp_ms
        .map(|ts| i64::try_from(ts).map_err(|_| Error::InvalidCommentTimestamp))
        .transpose()
}

fn decode_comment_timestamp(raw: Option<i64>) -> Result<Option<u64>, Error> {
    raw.map(|ts| u64::try_from(ts).map_err(|_| Error::InvalidRecord("comment timestamp_ms")))
        .transpose()
}

fn catalog_options() -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .foreign_keys(true)
        .synchronous(SqliteSynchronous::Full)
        .busy_timeout(std::time::Duration::from_secs(5))
        .pragma("trusted_schema", "OFF")
        .pragma("cache_size", "-16000")
        .pragma("temp_store", "MEMORY")
}

fn database_path(path: &Path) -> Result<PathBuf, Error> {
    let path = std::path::absolute(path)?;
    if path.to_str().is_none() {
        return Err(
            io::Error::new(io::ErrorKind::InvalidInput, "Catalog paths must be UTF-8").into(),
        );
    }
    Ok(path)
}

fn ensure_catalog_destination_unused(path: &Path) -> io::Result<()> {
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let mut candidate = path.as_os_str().to_os_string();
        candidate.push(suffix);
        let candidate = Path::new(&candidate);
        match fs::symlink_metadata(candidate) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "Catalog destination or SQLite sidecar already exists: {}",
                        candidate.display()
                    ),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn publish_catalog(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut stage = tempfile::NamedTempFile::with_prefix_in(".assetcraft-", parent)?;
    stage.write_all(bytes)?;
    RealFs.sync(stage.as_file())?;
    ensure_catalog_destination_unused(path)?;
    drop(stage.persist_noclobber(path)?);
    // Publication has completed. A directory sync is best effort, as in craft-atomic.
    let _ = RealFs.sync_dir(parent);
    Ok(())
}

fn check_header(path: &Path) -> Result<(), Error> {
    let mut file = local_file::open_catalog_header(path)?;
    check_header_file(&mut file)
}

fn check_header_file(file: &mut fs::File) -> Result<(), Error> {
    if !file.metadata()?.is_file() {
        return Err(Error::NotARegularFile);
    }
    let mut header = [0; 72];
    match file.read_exact(&mut header) {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(Error::UnrecognizedCatalog);
        }
        result => result?,
    }
    if &header[..16] != b"SQLite format 3\0" {
        return Err(Error::UnrecognizedCatalog);
    }
    // The database header stores user_version at byte 60 and application_id at byte 68.
    let word = |offset| u32::from_be_bytes(std::array::from_fn(|byte| header[offset + byte]));
    check_version(word(68), word(60))
}

fn check_version(application_id: u32, schema: u32) -> Result<(), Error> {
    if application_id != APPLICATION_ID {
        return Err(Error::UnrecognizedCatalog);
    }
    if !(SCHEMA_BASELINE..=SCHEMA_VERSION).contains(&schema) {
        return Err(Error::UnsupportedSchema(schema));
    }
    Ok(())
}

async fn apply_migrations(db: &mut SqliteConnection, from_version: u32) -> Result<(), Error> {
    const MIGRATIONS: &[(u32, &str, bool)] = &[
        (SCHEMA_BASELINE + 1, POINT_COMMENTS_SCHEMA, false),
        (COMMENT_IDS_VERSION, COMMENT_IDS_SCHEMA, false),
        (RASTER_VERSION, RASTER_SCHEMA, true),
        (DOCUMENT_VERSION, DOCUMENT_SCHEMA, false),
        (VIDEO_VERSION, VIDEO_SCHEMA, false),
        (MODEL_VERSION, MODEL_SCHEMA, false),
        (EXTENDED_ASSET_VERSION, EXTENDED_ASSET_SCHEMA, false),
        (LIBRARY_KIND_VERSION, LIBRARY_KIND_SCHEMA, false),
        (MANAGED_CONTENT_VERSION, MANAGED_CONTENT_SCHEMA, false),
        (SHARED_PRIMARY_VERSION, SHARED_PRIMARY_SCHEMA, false),
        (LIBRARY_FORMAT_SCHEMA_VERSION, LIBRARY_FORMAT_SCHEMA, false),
        (CONTENT_LIBRARY_VERSION, CONTENT_LIBRARY_SCHEMA, false),
        (
            PERFORMANCE_INDEXES_VERSION,
            PERFORMANCE_INDEXES_SCHEMA,
            false,
        ),
        (
            PHASE1_INTELLIGENCE_VERSION,
            PHASE1_INTELLIGENCE_SCHEMA,
            false,
        ),
        (PHASE2_OCR_STAGE_VERSION, PHASE2_OCR_STAGE_SCHEMA, false),
        (PHASE3_SEMANTIC_VERSION, PHASE3_SEMANTIC_SCHEMA, false),
        (FTS_ROWID_VERSION, FTS_ROWID_SCHEMA, false),
        (CURSOR_INDEX_VERSION, CURSOR_INDEX_SCHEMA, false),
        (FORCED_OCR_VERSION, FORCED_OCR_SCHEMA, false),
        (STAGE_REVISION_VERSION, STAGE_REVISION_SCHEMA, false),
        (PROVENANCE_LICENSE_VERSION, PROVENANCE_LICENSE_SCHEMA, false),
        (WATCH_FOLDERS_VERSION, WATCH_FOLDERS_SCHEMA, false),
        (TIMED_COMMENTS_VERSION, TIMED_COMMENTS_SCHEMA, false),
        (CATEGORY_ORDER_VERSION, CATEGORY_ORDER_SCHEMA, false),
    ];
    for &(target_version, sql, check_foreign_keys) in MIGRATIONS {
        if from_version < target_version {
            sqlx::raw_sql(sql).execute(&mut *db).await?;
            if check_foreign_keys
                && sqlx::query("PRAGMA foreign_key_check")
                    .fetch_optional(&mut *db)
                    .await?
                    .is_some()
            {
                return Err(Error::InvalidRecord("foreign keys"));
            }
        }
    }
    if from_version < PHASE1_INTELLIGENCE_VERSION {
        phase1::ensure_v20_columns(db).await?;
    }
    if from_version < FTS_ROWID_VERSION {
        phase1::rebuild_fts_in_tx(db).await?;
    }
    if from_version < TIMED_COMMENTS_VERSION {
        ensure_v29_columns(db).await?;
    }
    if from_version < CATEGORY_ORDER_VERSION {
        ensure_v30_columns(db).await?;
    }
    Ok(())
}

async fn ensure_v30_columns(db: &mut SqliteConnection) -> Result<(), Error> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('folder') WHERE name = 'sort_order')",
    )
    .fetch_one(&mut *db)
    .await?;
    if !exists {
        sqlx::raw_sql("ALTER TABLE folder ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0;")
            .execute(&mut *db)
            .await?;
    }
    sqlx::raw_sql(
        "CREATE INDEX IF NOT EXISTS folder_parent_order ON folder(parent_id, sort_order, name, id);",
    )
    .execute(&mut *db)
    .await?;
    Ok(())
}

async fn ensure_v29_columns(db: &mut SqliteConnection) -> Result<(), Error> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('asset_comment') WHERE name = 'timestamp_ms')",
    )
    .fetch_one(&mut *db)
    .await?;
    if !exists {
        sqlx::raw_sql(
            "ALTER TABLE asset_comment ADD COLUMN timestamp_ms INTEGER CHECK (timestamp_ms IS NULL OR timestamp_ms >= 0);",
        )
        .execute(&mut *db)
        .await?;
    }
    sqlx::raw_sql(
        "CREATE INDEX IF NOT EXISTS asset_comment_timestamp ON asset_comment(asset_id, timestamp_ms);",
    )
    .execute(&mut *db)
    .await?;
    Ok(())
}

fn resolve_file(path: &Path) -> Result<PathBuf, Error> {
    let path = fs::canonicalize(path)?;
    if !fs::metadata(&path)?.is_file() {
        return Err(Error::NotARegularFile);
    }
    Ok(path)
}

// Keep large APP/COM payloads out of the detection buffer. Seeking over their
// declared lengths leaves memory bounded even for files with split ICC profiles.
fn jpeg_after_metadata(file: &mut fs::File, length: u64) -> Result<Format, Error> {
    let mut reader = io::BufReader::new(file);
    reader.seek(SeekFrom::Start(2))?;
    let mut pos = 2;
    while pos + 2 <= length {
        let mut marker = [0; 2];
        reader.read_exact(&mut marker)?;
        if marker[0] != 0xff {
            return Err(Error::UnsupportedImage);
        }
        pos += 2;
        match marker[1] {
            0xf7 => return Ok(Format::JpegLs),
            0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => return Ok(Format::Jpeg),
            0xff => {
                reader.seek_relative(-1)?;
                pos -= 1;
            }
            0x01 | 0xd0..=0xd7 => {}
            0x00 | 0xd8..=0xda => return Err(Error::UnsupportedImage),
            _ => {
                let mut bytes = [0; 2];
                if pos + 2 > length {
                    return Err(Error::UnsupportedImage);
                }
                reader.read_exact(&mut bytes)?;
                let segment = u16::from_be_bytes(bytes);
                if segment < 2 || u64::from(segment) > length - pos {
                    return Err(Error::UnsupportedImage);
                }
                reader.seek_relative(i64::from(segment) - 2)?;
                pos += u64::from(segment);
            }
        }
    }
    Err(Error::UnsupportedImage)
}

fn inspect_file(path: PathBuf) -> Result<Asset, Error> {
    let mut file = local_file::open_read(&path)?;
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(Error::NotARegularFile);
    }
    let mut original = (&mut file).take(before.len());
    let mut head = Vec::with_capacity(HEAD);
    (&mut original).take(HEAD as u64).read_to_end(&mut head)?;
    let mut detector = PrefixDetector::new();
    let detected = Format::document(&path, &head)
        .or_else(|| Format::additional(&path, &head))
        .or_else(|| Format::video(&head))
        .or_else(|| Format::model(&path, &head, before.len()));
    let detected = if detected.is_none() && Format::lottie_name(&path) {
        let mut probe = head.clone();
        (&mut original)
            .take((Format::LOTTIE_JSON_PROBE_BYTES - probe.len()) as u64)
            .read_to_end(&mut probe)?;
        original.set_limit(before.len() - head.len() as u64);
        original
            .get_mut()
            .seek(SeekFrom::Start(head.len() as u64))?;
        Format::lottie_json(&path, &probe)
    } else {
        detected
    };
    let format = if let Some(format) = detected {
        format
    } else {
        loop {
            match detector.detect(&head) {
                Detection::NeedBytes(next)
                    if next > head.len()
                        && next <= (1024 * 1024)
                        && next as u64 <= before.len() =>
                {
                    let additional = next - head.len();
                    (&mut original)
                        .take(additional as u64)
                        .read_to_end(&mut head)?;
                    if head.len() < next {
                        return Err(Error::FileChanged);
                    }
                }
                Detection::NeedBytes(next)
                    if next > 1024 * 1024 && head.starts_with(&[0xff, 0xd8]) =>
                {
                    let source = original.get_mut();
                    let format = jpeg_after_metadata(source, before.len())?;
                    source.seek(SeekFrom::Start(head.len() as u64))?;
                    break format;
                }
                Detection::NeedBytes(_) => {
                    break Format::text(&path, &head, before.len())
                        .ok_or(Error::UnsupportedImage)?;
                }
                Detection::Format(codec) => {
                    const TGA_FOOTER: &[u8; 18] = b"TRUEVISION-XFILE.\0";
                    if codec == ImageCodec::Tga && before.len() >= TGA_FOOTER.len() as u64 {
                        let mut footer = [0; TGA_FOOTER.len()];
                        let source = original.get_mut();
                        source.seek(SeekFrom::End(-(TGA_FOOTER.len() as i64)))?;
                        source.read_exact(&mut footer)?;
                        source.seek(SeekFrom::Start(head.len() as u64))?;
                        if &footer == TGA_FOOTER {
                            break Format::Tga;
                        }
                    }
                    break Format::from_prefix(&path, &head, codec)
                        .or_else(|| Format::text(&path, &head, before.len()))
                        .ok_or(Error::UnsupportedImage)?;
                }
                Detection::Unknown => {
                    let format = Format::bundle(&path, &head, original.get_mut())
                        .or_else(|| Format::text(&path, &head, before.len()))
                        .ok_or(Error::UnsupportedImage)?;
                    original
                        .get_mut()
                        .seek(SeekFrom::Start(head.len() as u64))?;
                    break format;
                }
            }
        }
    };
    let mut digest = Sha256::new();
    digest.update(head);
    io::copy(&mut original, &mut digest)?;
    if original.limit() != 0 {
        return Err(Error::FileChanged);
    }
    ensure_same_file(&path, &before)?;
    let display_name = path
        .file_name()
        .ok_or(Error::NotARegularFile)?
        .to_string_lossy()
        .into_owned();
    Ok(Asset {
        id: Uuid::new_v4(),
        path,
        managed_compound: false,
        display_name,
        format,
        sha256_at_import: digest.finalize().into(),
        imported_at_unix_ms: Utc::now().timestamp_millis(),
    })
}

fn ensure_same_file(path: &Path, before: &fs::Metadata) -> Result<(), Error> {
    let after = fs::metadata(path)?;
    if !after.is_file() || before.len() != after.len() || before.modified()? != after.modified()? {
        return Err(Error::FileChanged);
    }
    #[cfg(unix)]
    if before.dev() != after.dev()
        || before.ino() != after.ino()
        || before.ctime() != after.ctime()
        || before.ctime_nsec() != after.ctime_nsec()
    {
        return Err(Error::FileChanged);
    }
    Ok(())
}

fn stored_path(path: &Path, managed_root: Option<&Path>) -> Option<Vec<u8>> {
    match managed_root {
        Some(root) => {
            let relative = path.strip_prefix(root).ok()?;
            Some(
                relative
                    .to_str()?
                    .replace(std::path::MAIN_SEPARATOR, "/")
                    .into_bytes(),
            )
        }
        None => Some(local_file::encode_path(path)),
    }
}

async fn find_path(
    db: &mut SqliteConnection,
    path: &Path,
    managed_root: Option<&Path>,
) -> Result<Option<Asset>, Error> {
    let Some(stored) = stored_path(path, managed_root) else {
        return Ok(None);
    };
    if let Some(row) = sqlx::query("SELECT * FROM asset WHERE path = ?")
        .bind(stored)
        .fetch_optional(&mut *db)
        .await?
    {
        return read_asset(&row, managed_root).map(Some);
    }
    let Some(relative) =
        managed_root.and_then(|root| path.strip_prefix(root.join("content").join("sha256")).ok())
    else {
        return Ok(None);
    };
    let Some(name) = relative.file_name().and_then(|name| name.to_str()) else {
        return Ok(None);
    };
    if name.len() != 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || relative.parent() != Some(Path::new(&name[..2]))
    {
        return Ok(None);
    }
    sqlx::query("SELECT a.* FROM managed_asset_file f JOIN asset a ON a.id = f.asset_id
        WHERE f.digest = unhex(?) AND f.relative_path = '' AND a.sha256_at_import = f.digest
        AND (substr(CAST(a.path AS TEXT),1,15) = 'content-assets/' OR substr(CAST(a.path AS TEXT),1,14) = 'bundle-assets/')
        ORDER BY a.path < CAST('content-assets/' AS BLOB), a.path LIMIT 1")
        .bind(name).fetch_optional(db).await?.as_ref().map(|row| read_asset(row, managed_root)).transpose()
}

fn read_id(row: &sqlx::sqlite::SqliteRow) -> Result<Uuid, Error> {
    Uuid::from_slice(row.try_get::<&[u8], _>("id")?).map_err(|_| Error::InvalidRecord("id"))
}

fn read_asset(row: &sqlx::sqlite::SqliteRow, managed_root: Option<&Path>) -> Result<Asset, Error> {
    let format = Format::from_id(row.try_get("format")?).ok_or(Error::InvalidRecord("format"))?;
    let bytes: Vec<u8> = row.try_get("path")?;
    let id = read_id(row)?;
    let digest = row
        .try_get::<&[u8], _>("sha256_at_import")?
        .try_into()
        .map_err(|_| Error::InvalidRecord("sha256_at_import"))?;
    let managed_compound = managed_root.is_some() && bytes.starts_with(b"bundle-assets/");
    let path = match managed_root {
        Some(root) => managed::resolve_path(root, id, &bytes, digest)?,
        None => local_file::decode_path(bytes).ok_or(Error::InvalidRecord("path"))?,
    };
    Ok(Asset {
        id,
        path,
        managed_compound,
        display_name: row.try_get("display_name")?,
        format,
        sha256_at_import: digest,
        imported_at_unix_ms: row.try_get("imported_at_unix_ms")?,
    })
}
