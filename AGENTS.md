# AGENTS.md

Guide for coding agents that work on Blackhole-Kitchen.

## Project

Blackhole-Kitchen is an Android image kitchen desktop app. It unpacks and repacks Android system, vendor and boot images. Users can edit file permissions and SELinux contexts in `.perms/` before repack.

Stack:
- Backend: Rust with Tauri 2 (`src-tauri/`).
- UI: plain HTML, CSS and JS in `ui/`. No framework, no bundler, no Python.
- Tools: prebuilt `imgkit`, `magiskboot` and `img2simg` in `binaries/<platform>/`. Do not edit these binaries.

## Layout

- `src-tauri/src/lib.rs` - Tauri commands, app state and setup. The UI calls these commands with `window.__TAURI__.core.invoke`.
- `src-tauri/src/kitchen.rs` - core logic: unpack, repack, project model, `.perms`, tests.
- `ui/index.html`, `ui/main.js`, `ui/style.css` - the UI. Material 3 Expressive style, sidebar, light/dark theme.
- `packaging/arch/` - `PKGBUILD`, `make-pkg.sh`, `make-repo.py`.
- `.github/workflows/ci.yml` - CI: Rust tests, Linux build, Arch package and repo, Pages deploy, Windows build.
- `todo.md` - planned work. Read it before you start.

## Data model

- Work folder default: `<Documents>/Blackhole-Kitchen/work`.
- One project = one folder: `<work>/<project name>/`.
  - `project.json` - project metadata (`name`, `created`).
  - `<image stem>/` - unpacked files of one image.
    - `.perms/fs_config` - path uid gid mode [capabilities]
    - `.perms/selinux_file_contexts` - path pattern context
    - `.perms/image.json` - `ImageInfo` (`name`, `kind` fs|boot, `fs_type`, `sparse`, `mount_point`, `label`, `source`).
- Old single-image projects (unpacked image directly in the project folder) are moved into the new layout by `ensure_project`.
- Repacked images go to `<work>/rebuilt/<name>.img` by default.
- Folders that start with `.` and the `rebuilt` folder are not projects.

## Rules for code changes

- Heavy commands must run on a worker thread. Use the `blocking()` helper in `lib.rs` (`spawn_blocking`). Never run `imgkit`, `magiskboot` or `img2simg` on the main thread. A frozen main thread caused the app to crash when the user closed it during unpack.
- `Kitchen` must stay `Clone` (it is moved into blocking closures).
- Edit existing files before you create new files.
- Follow the existing UI style: Material 3 Expressive, sidebar, light/dark theme, no new libraries.
- Keep replies short and in simple English (ASD-STE100).
- Do not run hard-to-undo commands (`git push`, `git reset`, deploy, install packages on the user's system) unless the user asks.

## Checks

- Rust tests: `cargo test --manifest-path src-tauri/Cargo.toml --lib`. This runs real `imgkit` pack/unpack/repack tests and takes a few minutes.
- Local `cargo check` is slow on the user's machine. The GitHub Actions Linux job is often faster and is the reliable check (~5-6 min).
- Do not run broad test suites, browser tests or screenshots unless the user asks.
- CI can be watched with:
  - `gh run list -R Bocchi-The-Dev/Blackhole-Kitchen -L 1 --json databaseId -q '.[0].databaseId'`
  - `gh run view <id> -R Bocchi-The-Dev/Blackhole-Kitchen --json jobs -q '.jobs[]|[.name,.status,.conclusion]|@tsv'`

## Arch package release flow

The repo is public. CI publishes an unsigned pacman repository on GitHub Pages.

1. Make the code change.
2. Bump `pkgrel` in `packaging/arch/PKGBUILD` (for example `4` -> `5`).
3. Commit and push to `main`.
4. Wait for CI run `Rust tests (Arch Linux)`, `Build (Linux)`, `Publish Arch repository (GitHub Pages)` and `Build (Windows)` to pass.
5. Package URL: `https://bocchi-the-dev.github.io/Blackhole-Kitchen/arch/x86_64/blackhole-kitchen-<pkgver>-<pkgrel>-x86_64.pkg.tar.zst`.
6. Install on Arch with `sudo pacman -U <file>` (or `sudo pacman -Sy blackhole-kitchen` after the user added the repo and `SigLevel = Optional TrustAll`).
7. Relaunch the app. The installed binary is `/usr/bin/blackhole-kitchen`. Its tools are in `/usr/lib/Blackhole Kitchen/_up_/binaries/linux-x86_64/`.

Do not put local passwords, paths or secrets in this file or in commits.

## Testing with a real image

- A full `system.img` unpack takes about 7 minutes on a slow disk. Use `timeout` or a background run.
- `imgkit` prints progress lines to its output, for example: `system.img extracting... 12.5% [1000/8034]`.
- `imgkit` panics with "Broken pipe" if its output pipe closes. Always read its output fully.
- A failed unpack can leave a `.<name>.unpack` folder in the project folder. Clean it up.

## Current todo

See `todo.md`. The next planned feature is a progress bar for extracting and repacking. Parse the percent and `[done/total]` counts from `imgkit` output, send progress to the UI (Tauri event or polling command), and show it on the Projects page and the unpack/repack dialogs.
