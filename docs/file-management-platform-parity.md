# File Management platform parity

AssetCraft's File Management workspace browses local files and the operating system's Trash. The library catalog has its own Trash.

| Feature | Linux | macOS | Windows | Implementation and gaps |
| --- | --- | --- | --- | --- |
| Browse folders, navigate paths and use history | Implemented | Implemented | Implemented | Breadcrumbs use native paths. The address shortcut is Ctrl+L on Linux and Windows and Command+L on macOS. |
| Places and pinned folders | Implemented | Implemented | Implemented | Pins are stored in desktop settings. Standard Places depend on which folders the app can discover. |
| File System sidebar | Root and available media paths | Root and `/Volumes` when available | Root of the drive containing the home folder | The sidebar uses platform-specific paths. Windows drive discovery is missing. Other accessible drives can be reached through the address field. |
| Filter, sort, list, grid, previews and new folder | Implemented | Implemented | Implemented | The filter searches the current folder. Preview availability depends on the file format. |
| Open files in the default app | Implemented | Implemented | Implemented | Uses the system's file handler. |
| Rename | Implemented | Implemented | Missing | AssetCraft requires an atomic rename that preserves an existing destination. The current backend implements that operation on Linux and macOS. |
| Copy, cut, paste and drag into folders | Implemented | Missing | Missing | The current editing backend and UI paths use Linux system tools. |
| Extract archives in place | Conditional | Missing | Missing | Linux requires Bubblewrap and a supporting archive decoder. An equivalent isolated extraction backend is missing on macOS and Windows. |
| Move a file to system Trash | Implemented | Missing | Missing | The file action uses GIO on Linux. macOS and Windows need their own move-to-Trash implementations. |
| List and refresh system Trash | Implemented | Conditional | Implemented | Uses GIO and its Trash backend on Linux, direct access to the user's Trash folders on macOS, and Shell COM on Windows. macOS may require Full Disk Access. |
| Empty system Trash | Implemented | Conditional | Implemented | Requires confirmation. Uses GIO on Linux, the readable per-user Trash folders on macOS, and `Clear-RecycleBin` on Windows. macOS requires access to the Trash folders. AssetCraft refreshes afterward and reports remaining entries or inspection errors. |
| Restore to the original location | Implemented | Out of scope | Implemented, native verification pending | Linux runs GIO as a separate process and rechecks the item identity and original location before invoking restore. Windows uses the Recycle Bin's Shell COM item and rejects a conflicting destination. If the Shell reports that it cannot move the item directly, use File Explorer. On macOS, Finder offers Put Back. |

## Verification

- The Linux integration test lists, restores and empties a disposable Trash using real GIO inside Bubblewrap. It covers duplicate names, non-UTF-8 bytes, a missing original folder, a stale entry, and conflicts with both files and dangling symlinks. The test reports unavailable isolation or GIO prerequisites when run with `--nocapture`.
- The filesystem emptying test runs on Linux and macOS. It covers symlink targets, a symlink in the Trash root path, a mismatched owner and repeated emptying. The Windows destination test covers full filenames and rejects invalid path components.
- Native macOS and Windows Trash behavior still requires verification. On macOS, exercise Access denied, Access granted and a mounted external volume. On Windows, exercise listing and emptying across drives. For restore, verify Shell metadata, duplicate names, destination conflicts and missing original folders on a native desktop.
- When a change affects platform parity, update the affected row with the reason for any gap and record which platforms were exercised.
