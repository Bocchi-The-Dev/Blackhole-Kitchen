# Blackhole-Kitchen

## NOTICE: THE WINDOWS VERSION MAY NOT WORK AS WELL AS THE LINUX VERSION, I DO NOT TEST ON WINDOWS!!

Android image kitchen with a Tauri (Rust + web UI) interface.

Supported images:

| Image | Unpack | Repack |
| --- | --- | --- |
| `system.img`, `system_ext.img`, `product.img`, `vendor.img`, `vendor_dlkm.img` (ext4, erofs, f2fs, raw or sparse) | yes | yes (Linux; Windows needs system tools on `PATH`) |
| `boot.img`, `init_boot.img`, `vendor_boot.img` | yes | yes |

## How it works

Command line tools do the heavy work:

- `imgkit` (from MIO-KITCHEN) unpacks ext4, erofs and f2fs images, including fs_config and file_contexts.
- System `mkfs.ext4` and `debugfs` (e2fsprogs) repack ext4 images. `debugfs` applies owners, modes, timestamps and SELinux labels.
- System `mkfs.erofs` (erofs-utils 1.7.1 or newer, with Zstd support for Zstd compression) repacks erofs images from a tar stream, including owners, modes, timestamps and SELinux labels.
- System `mkfs.f2fs` (f2fs-tools) and `sload_f2fs` (android-tools) or `sload.f2fs` repack f2fs images, including owners, modes, timestamps, SELinux labels and F2FS compression.
- `magiskboot` unpacks and repacks boot images.
- `img2simg` converts a raw image back to sparse format when the source image was sparse.

Repack needs the system filesystem tools on `PATH`:

- Arch Linux: `sudo pacman -S erofs-utils f2fs-tools e2fsprogs android-tools`
- Debian/Ubuntu: `sudo apt install erofs-utils f2fs-tools e2fsprogs` for EXT4 and EROFS. For F2FS, use a `sload_f2fs` that supports Android `fs_config` and LZ4 (Arch `android-tools` provides one); Ubuntu 24.04's `f2fs-tools` `sload.f2fs` ignores `fs_config` and has no LZ4 compression, and its `erofs-utils` has no Zstd support.
- Windows: boot image repack uses bundled `magiskboot`, but filesystem repack needs `mkfs.ext4`, `debugfs`, `mkfs.erofs`, `mkfs.f2fs` and `sload_f2fs`/`sload.f2fs` on `PATH`; the Windows build does not bundle these tools.

Repack notes:

- EXT4 and EROFS repack apply uid, gid, mode, mtime and SELinux label. Linux capabilities (`capabilities=...` in `fs_config`) are applied only for F2FS.
- F2FS root directory mode stays `0755` (set by `mkfs.f2fs`); child entries use `fs_config`.
- `sload` must report that it loaded `fs_config`. The app rejects `sload` builds that ignore `fs_config` instead of writing wrong Android permissions.

The app is in `src-tauri/` (Rust). The UI is plain HTML, CSS and JS in `ui/`. It follows a Material 3 Expressive style with a sidebar for Home, Unpack and Repack, and a light/dark theme switch.

### Features

- Pick the image file and work folder with native file dialogs.
- Projects page: create projects, add images to a project with the file picker, remove images, rename a project, delete a project, open the project folder, and search projects.
- Each project is a folder in the work folder (`<work folder>/<project name>/`) with a `project.json` file and one subfolder per unpacked image.
- Home page with an overview of all projects in the work folder.
- Old single-image project folders are moved into the new layout automatically.
- Repack a filesystem project as EXT4, EROFS or F2FS (or keep the original type).
- Choose raw or sparse output for filesystem images.
- For EROFS, choose the compression algorithm (LZ4, LZ4 HC, Zstd, LZMA, Deflate) and level.
- For F2FS, choose compression and the algorithm (LZ4 or LZO; LZO needs a `sload_f2fs` or `sload.f2fs` built with LZO support).
- Live progress for unpacking and repacking.

### Arch Linux package

CI builds the Arch package and publishes a pacman repository on GitHub Pages.
Add this to `/etc/pacman.conf`:

```ini
[blackhole-kitchen]
SigLevel = Optional TrustAll
Server = https://bocchi-the-dev.github.io/Blackhole-Kitchen/arch/x86_64
```

The repository is not signed yet, so the `SigLevel` line is needed.

Then install with:

```sh
sudo pacman -Syu blackhole-kitchen
```

### `.perms` folder

Each unpacked image folder has a `.perms` folder:

```
work/<project>/
  project.json
  <image>/
    .perms/
      fs_config               # path uid gid mode [capabilities]
      selinux_file_contexts   # path pattern selinux context
      image.json              # type, sparse flag, mount point and source path
    ...unpacked files...
```

Edit `fs_config` and `selinux_file_contexts` before you repack. The repack uses your edited files.

Repacked images are written to `<work folder>/rebuilt/<name>.img`.

## Build and run

Needs Rust, Node.js 20+ and the Tauri system libraries (Linux).

```sh
npm install
npm run dev      # run the app
npm run build    # build installers, output in src-tauri/target/release/bundle/
```

On Linux you also need: `libwebkit2gtk-4.1-dev build-essential curl wget file libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev`.

## Binaries

- `binaries/linux-x86_64/` (Linux x86_64)
- `binaries/windows-x86_64/` (Windows x86_64)

The tools come from [MIO-KITCHEN-SOURCE](https://github.com/ColdWindScholar/MIO-KITCHEN-SOURCE).

## CI

`.github/workflows/ci.yml` runs on GitHub Actions for pushes, pull requests and manual runs:

- **Rust tests (Arch Linux):** runs the Rust tests in an Arch Linux container with the same filesystem tools as the Arch package (`erofs-utils`, `f2fs-tools`, `android-tools`, `e2fsprogs`).
- **Build (Linux):** builds the portable binary, packages the `.deb` and the Arch package (`.pkg.tar.zst`), and builds the pacman repository in `pages/arch/x86_64/`. It uploads the `.deb`, the portable binary, the Arch package and, on pushes to `main`, the Pages artifact.
- **Publish Arch repository:** deploys the pacman repository to GitHub Pages on pushes to `main` after the tests and Linux build pass.
- **Windows:** builds the NSIS installer and uploads the portable binary with its bundled tools.

The Arch package is made from the same portable Linux binary as the `.deb`, so the build job does not need Docker or an Arch container. The test job runs in an Arch Linux container. Locally, `packaging/arch/PKGBUILD` still works with `makepkg` on Arch.
