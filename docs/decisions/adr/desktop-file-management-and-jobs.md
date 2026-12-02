# Desktop file management, managed originals, and jobs

This record explains the decisions behind the desktop File Manager, managed-library imports and conversion, and the Jobs footer. The [platform parity matrix](../../file-management-platform-parity.md) tracks feature availability and verification on Linux, macOS, and Windows.

## Filesystem and catalog ownership

The File Manager works on the filesystem. Libraries work on a SQLite catalog. A linked library keeps references to files at their existing paths. A managed library owns copies under its package's `originals/` directory, using asset UUIDs to name them. Categories are catalog metadata. The catalog Trash and system Trash are distinct workflows. This keeps removal of a catalog reference independent of a filesystem deletion.

The desktop and CLI share catalog behavior. The catalog layer handles durable changes and returns the verified originals that an optional cleanup can act on. The desktop owns the confirmation, job scheduling, and operating system call. Keeping the Trash call out of the database transaction lets an import stay committed even when the OS refuses to move an original. [Catalog core](../../../crates/assetcraft-core/src/lib.rs) · [Managed storage](../../../crates/assetcraft-core/src/managed.rs)

## Shared browsing with native filesystem operations

Folder enumeration uses `std::fs` and native `PathBuf` values across the three platforms. This gives navigation and file identity one representation while retaining platform-specific paths. The current folder has a nonrecursive watch using inotify, FSEvents, or ReadDirectoryChangesW. A change schedules a refresh on the File Manager worker, and the result applies only to the same visible folder. The refresh is silent so external changes do not insert a progress row into the content area.

File transfers and system Trash operations use native facilities where platform behavior matters. Linux uses Rust and rustix for transfers and implements the FreeDesktop Trash layout. macOS uses Foundation for copying and moving an item to Trash, with native no-replace rename for publication. Finder handles emptying and restoring from Trash. This avoids AssetCraft recursively deleting a directory that Finder concurrently moves out of Trash. Windows uses Shell COM for copying and Recycle Bin operations and a native no-replace move for publication.

Copies are staged on the destination filesystem and published without replacing an existing entry. A same-filesystem move uses an atomic no-replace rename. A cross-filesystem move publishes a complete destination and reports a recovery location when source data is retained. Linux and macOS retain the source inode there so existing writers can finish. These rules prioritize preserving data when a transfer is interrupted or a destination name is taken. Cancellation timing and metadata support vary by platform. [Directory watch](../../../crates/assetcraft-desktop/src/desktop_directory_watch.rs) · [File Manager operations](../../../crates/assetcraft-desktop/src/desktop_files.rs) · [Platform limits](../../file-management-platform-parity.md)

## Managed import and conversion

Each desktop import into a managed library offers to move the originals to system Trash after import. Conversion from linked to managed offers the same choice. Both default to keeping originals. The import choice is shared by the picker, drag and drop, and the File Manager's Add to Library action. Linked imports continue to register references.

Desktop conversion stages and publishes a new package in the chosen destination folder, using the default libraries folder unless the user selects another, independently of the source catalog location. The recent entry switches to the published catalog. Moving the source folder afterwards leaves the new library accessible. The publisher preserves packages already occupying the preferred name. The publisher then tries ` - Managed` and numbered suffixes while preserving existing filesystem entries.

Cleanup starts after the import commits or the conversion publishes successfully. It verifies both the managed copy and the original against the recorded digest before requesting a move to system Trash. An import considers only newly committed managed copies. A rejected file or existing catalog entry cannot trigger cleanup. A failed verification or Trash call is recorded per file, and the successful import or conversion remains committed. If publication cannot be synced, the originals are kept. Other linked catalogs may still refer to the original paths, which is why cleanup requires a per-operation choice. [Managed import](../../../crates/assetcraft-core/src/lib.rs) · [Verification and cleanup](../../../crates/assetcraft-core/src/managed.rs) · [Package publication](../../../crates/assetcraft-desktop/src/main.rs)

### Assets with companion files

Managed storage keeps a file that has discoverable companions in its own directory under the asset UUID shard. It retains each companion's relative path and the primary file's bytes. It copies only discovered resources. The catalog points at the primary file after the bundle is fully copied and verified. Existing single-file layouts are still readable. Emptying the library Trash moves the managed bundle as a unit. The optional source cleanup checks the companions again and moves only the catalogued original. Companion files at the source may be shared by other assets.

| Format | References handled |
| --- | --- |
| glTF and GLB | Local buffers and images, including percent-encoded URI paths. Embedded data stays in the primary file. |
| Wavefront OBJ | Material libraries and the texture references exposed by Craft's MTL parser. |
| SVG and SVGZ | Local `image`, `feImage`, and `use` references, linked stylesheets, inline CSS `url()` references, and CSS imports. |
| COLLADA | Image `init_from` references and local external `instance_*` URLs. |
| MaterialX | Explicit filename values and includes. |
| Lottie JSON | Local files named by asset directory and filename fields. |
| FBX | External texture paths exposed by Craft's scene reader. Embedded textures stay in the model. |
| OpenUSD | USDA asset paths, including local composition arcs. The USDC reader exposes asset-typed properties and reports unsupported external composition arcs. |
| DXF and DWG | XREF blocks, raster image definitions, and PDF, DWF, and DGN underlay records. DWG uses Craft's isolated DXF bridge for reference inspection while preserving the original drawing bytes. |
| After Effects | AEP and AEPX local footage and explicit numbered or listed sequences exposed by Craft. |

The supported nested document formats are resolved recursively. Absolute paths, network references, and paths leaving the reference directory are never followed. For After Effects footage, those links are recorded as unresolved and the project can still be imported or converted. Other readers reject those paths. Resources missing at the source are reported on import in Linked and Managed libraries. Managed import and conversion commit the primary file and the available resources with a warning and keep the incomplete asset’s original. Losing a resource that was available during preflight aborts the copy. A future repair action can accept a user-selected source folder and fill the reported relative paths without overwriting existing resources. The scope of a resolver is the asset folder, with capability-relative opens for resources. An interrupted process can leave an uncatalogued bundle directory. Rollback during a normal return removes the bundle created by the failed transaction.

Paths must be relocatable without changing the primary file. Absolute or remote project links need to be relinked to relative paths before Managed import. USDC external composition paths, package selectors, dynamic resource expressions, and links hidden from the available format readers remain outside this coverage. DWG inspection refuses known reference-related losses reported by the isolated bridge. [Resource discovery](../../../crates/assetcraft-core/src/managed_resources.rs) · [Format-specific readers](../../../crates/assetcraft-core/src/managed_resources/advanced.rs) · [Managed storage](../../../crates/assetcraft-core/src/managed.rs)

### Approved target for shared, versioned resources

Catalog schema 15 introduced primary and companion bindings. Schema 16 introduced direct blob references for standalone assets. SQLite schema 18 supports Managed Library Format 2, which resolves both standalone and compound primary files directly to verified SHA-256 blobs. A compound asset retains an independent catalog identity and its relative resource bindings. Thumbnails and viewers reconstruct the required layout in temporary storage on demand. A preview can use the verified files available for an incomplete asset. External opening and export require the complete set. Purging assets removes catalog references and retains blobs until `compact-managed` reclaims those without remaining bindings.

- A content digest identifies a stored copy. Several models and an independently catalogued texture can refer to the same immutable bytes. Companion-only files such as geometry buffers appear among the model's dependencies. A user can catalog a reusable texture as an asset with its own metadata and a **Used by** view.
- Each dependency records the version it uses and the relative path expected by the principal file. Importing a new texture version keeps existing bindings. Replacing a texture from one model changes that model's binding. **Used by** allows the user to select several models for a deliberate update. Versions referenced by assets in the library Trash remain available for restore.
- Export and Open in another app materialize the principal file and its pinned dependencies in the required relative layout. Linked libraries keep filesystem references and report their dependency status.
- Linked and Managed imports report missing resources. Managed import or conversion requires confirmation before accepting an incomplete asset and retains its source original. The inspector should allow the missing files to be supplied later.

Open in another app uses the catalog job queue to materialize a temporary copy from the pinned contents. External edits affect the temporary copy. Assets imported before schema 15 still open from their existing path. The Managed asset inspector lists recorded dependencies, marks missing files, and shows which assets use the selected version, including assets in Trash. Missing-file confirmation and repair, selective version updates, and export controls remain open. Compaction reclaims cataloged blobs after their last binding is removed. An interruption between publishing a blob and committing its catalog row can leave an unregistered blob on disk. A later import of the same content can reuse it. Routine compaction leaves unregistered files in place. [Managed content and bindings](../../../crates/assetcraft-core/src/managed_content.rs)

### Library format and migrations

Library Format 1 remains the Linked layout and the migration baseline for older Managed packages. Managed Format 2 stores `catalog.sqlite` and `content/sha256` as permanent data. The SQLite schema tracks its own version through `PRAGMA user_version`. Opening an unknown layout version fails before browsing or editing assets.

The desktop migrates Format 1 Managed packages on open. The `compact-managed` CLI can also migrate or retry cleanup. It verifies the primary file and each available dependency, commits the new references and the layout version, then retires the verified working copies. A cleanup record allows retries after a commit followed by interrupted file removal. Modified, unregistered or unverifiable data are kept and reported. The migration removes empty legacy directories. Linked paths do not change.

Future catalog changes get a numbered SQL migration. Filesystem changes get a new format version and a migration for the affected kind. Tests use a previous-version catalog and its corresponding directory layout.

## Job scheduling and presentation

The desktop has two worker queues. The foreground worker services File Manager operations, folder refreshes, and short interactive work. A separate catalog worker runs asset imports, conversions, relinking, and emptying the library Trash. It has one active operation. An in-memory FIFO holds pending catalog jobs and dispatches the next after the active result is handled, including after failure. The conversion dialog can enqueue another library while the worker is occupied. Active and queued entries are checked by catalog path to prevent duplicate submissions.

Global FIFO scheduling keeps long catalog operations from competing during conversion, including when libraries reference files in common. Other catalog controls remain gated while a catalog job is active. The File Manager can still navigate and run its own operations. The two workers access the filesystem independently. Each operation handles failures caused by concurrent filesystem changes through its own verification and error reporting. A background conversion updates the library list without interrupting File Manager navigation or switching the user to a different library.

The Jobs control in the window’s bottom bar keeps a compact summary of active and queued work. A Craft dialog in the main window shows job names, available progress, transfer cancellation, and recent outcomes with selectable error text. Opening the dialog leaves the sidebar and main content layout in place. Folder refreshes are deliberately silent. The queue and recent outcomes live in memory. An orderly close waits for the active catalog work to drain. Restart recovery for persisted jobs, queued-job cancellation, and scheduling by individual resource are future design work.

Future indexing can use the same presentation and result reporting. Before adding an indexing worker, decide how a job identifies the catalog and its inputs, which writes it can overlap with, and how cancellation or interrupted work should be handled. The current FIFO treats a failed job as complete and advances to the next entry. [Desktop scheduler and Jobs dialog](../../../crates/assetcraft-desktop/src/main.rs)

## Verification

The desktop regression test holds a catalog job open, submits additional conversions, and checks FIFO dispatch, duplicate suppression, continuation after failure, and File Manager availability. The integration suite covers verified originals for managed import and conversion, destination collisions, cross-filesystem transfers, and Linux Trash interoperability. The parity matrix records native platform checks still to be run. [Desktop tests](../../../crates/assetcraft-desktop/src/main.rs) · [Integration tests](../../../crates/assetcraft-core/tests/it/main.rs) · [Platform verification](../../file-management-platform-parity.md#verification)
