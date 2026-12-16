# TODO

## Progress bar for extracting and repacking

Add a progress bar in the UI while an image is extracted or repacked.

- `imgkit` prints progress lines to its output. Example:
  `system.img extracting... 12.5% [1000/8034]`
- Parse the percent value (and the `[done/total]` counts) from the `imgkit` output.
- Send progress to the web UI while the worker thread runs. For example with a Tauri event or a polling command.
- Show a progress bar (Material 3 style) with the current stage, percent, and file count in the UI.
- Do the same for repack progress, if `imgkit` prints it. Check the repack output first.
- Clear the progress bar on success and on error.
- Show the progress on the Projects page and on the unpack/repack dialogs.
