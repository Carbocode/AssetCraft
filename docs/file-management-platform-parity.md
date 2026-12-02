# File Management platform parity

AssetCraft's File Management workspace browses local files and the operating system's Trash. The library catalog has its own Trash.

| Feature | Linux | macOS | Windows | Implementation and gaps |
| --- | --- | --- | --- | --- |
| Browse folders, navigate paths and use history | Implemented | Implemented | Implemented | Breadcrumbs use native paths. The address shortcut is Ctrl+L on Linux and Windows and Command+L on macOS. |
| Places and pinned folders | Implemented | Implemented | Implemented | Pins are stored in desktop settings. Standard Places depend on which folders the app can discover. |
| File System sidebar | Root and available media paths | Root and `/Volumes` when available | Root of the drive containing the home folder | The sidebar uses platform-specific paths. Windows drive discovery is missing. Other accessible drives can be reached through the address field. |
| Filter, sort, list, grid, previews and new folder | Implemented | Implemented | Implemented | The filter searches the current folder. Preview availability depends on the file format. |
| Open files in the default app | Implemented | Implemented | Implemented | Uses the system's file handler. |
| Automatic folder refresh | inotify | FSEvents | ReadDirectoryChangesW | A nonrecursive watch follows the active folder and refreshes it when external changes arrive. |
| Rename | Implemented | Implemented | Implemented | Uses atomic no-replace operations on all three platforms. |
| Copy, cut, paste and drag into folders | Rust and rustix | Foundation FileManager | Shell IFileOperation | The shared worker reports completed moves and per-item failures. Linux reports bytes during a copy. macOS and Windows check cancellation before and after the platform copy, before publishing it. Windows uses a native no-replace move for publication. |
| Extract archives in place | Conditional | Missing | Missing | Linux requires Bubblewrap and a supporting archive decoder. An equivalent isolated extraction backend is missing on macOS and Windows. |
| Move a file to system Trash | FreeDesktop Trash | Foundation FileManager | Shell ITransferSource::RecycleItem | Linux writes a trashinfo file and moves the original atomically to the Trash on the same filesystem. |
| List and refresh system Trash | FreeDesktop Trash | Conditional | Shell COM | macOS reads the user's Trash folders and may require Full Disk Access. |
| Empty system Trash | FreeDesktop Trash | In Finder | Shell IFileOperation | AssetCraft confirms before emptying on Linux and Windows. Linux claims each item by rename and refuses to traverse mounts during recursive removal. Finder handles macOS because an independent recursive deletion can continue after a folder is moved out of Trash. |
| Restore to the original location | Same filesystem | In Finder | Shell COM | A conflicting destination is preserved. Windows tries a staged Shell copy for items that cannot be moved directly, and removes the Trash entry after publication. |


On Linux, transfers copy ordinary files, directories and symbolic links, preserving permissions, timestamps, hard links to files within a copied tree and supported extended attributes. Special files require a same-filesystem move. A cross-filesystem move fails when it cannot preserve the original's owner or metadata. If another process reuses the original path before a failed move can roll back, AssetCraft reports the recovery path in the source folder. After a cross-filesystem move on Linux, macOS or Windows, the job reports the original’s recovery path on the source volume. Linux uses a visible `AssetCraft recovery-*` directory. Its recovery text file records the source and destination and, just before publication, the destination device and inode. After an interruption, AssetCraft shows the retained path and checks the recorded destination identity on the next launch. Acknowledge the reminder or defer it to a later launch. Both actions preserve the files. macOS and Windows use a `.assetcraft-move-*` directory. If the process stops before publication, the destination may be absent. The holding directory in the source parent contains the original under its previous basename. Normal completion reports that directory so writes through existing handles remain recoverable. The user can remove the recovery copy after closing those handles and verifying the destination.

## Verification

- The Linux integration test uses disposable Trash directories inside Bubblewrap. It covers GIO interoperability, native trash creation, mounted volumes, native emptying, duplicate names, non-UTF-8 bytes, stale entries and destination conflicts. GIO is a test reference. Linux recursive emptying requires the kernel's `openat2` support to block crossing mounts.
- The Linux transfer integration tests cover native filenames, dangling symlinks, metadata, hard links, existing destinations, a destination inside the source, cancellation and rollback across filesystems. The cross-filesystem test exercises a writable `/dev/shm` when it is on a separate filesystem.
- The filesystem listing test runs on Linux and macOS. It covers symlink targets, a symlink in the Trash root path and a mismatched owner. The Windows destination test covers full filenames and rejects invalid path components.
- The opt-in Windows integration test covers folder restore, duplicate names and destination conflicts using only its own Recycle Bin entries. Native macOS and Windows Trash behavior still requires verification. On macOS, exercise Access denied, Access granted and a mounted external volume. On Windows, exercise listing and emptying across drives. For restore, verify Shell metadata, duplicate names, destination conflicts and missing original folders on a native desktop.
- When a change affects platform parity, update the affected row with the reason for any gap and record which platforms were exercised.
