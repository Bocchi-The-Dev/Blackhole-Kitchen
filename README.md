# Blackhole-Kitchen

## NOTICE: THE WINDOWS VERSION MAY NOT WORK AS WELL AS THE LINUX VERSION, I DO NOT TEST ON WINDOWS!!

Android image kitchen with a Tauri (Rust + web UI) interface.

Supported images:

| Image | Unpack | Repack |
| --- | --- | --- |
| `system.img`, `system_ext.img`, `product.img`, `vendor.img`, `vendor_dlkm.img` (ext4, erofs, f2fs, raw or sparse) | yes | yes |
| `boot.img`, `init_boot.img`, `vendor_boot.img` | yes | yes |

## How it works

Bundled command line tools do the heavy work:

- `imgkit` (from MIO-KITCHEN) unpacks and repacks ext4, erofs and f2fs images, including fs_config and file_contexts.
- `magiskboot` unpacks and repacks boot images.
- `img2simg` converts a raw image back to sparse format when the source image was sparse.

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
sudo pacman -Sy blackhole-kitchen
```

### `.perms` folder

Each unpacked image folder has a `.perms` folder:

```
work/system/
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

- **Linux:** runs the Rust tests, builds the portable binary, packages the `.deb` and the Arch package (`.pkg.tar.zst`), and builds the pacman repository in `pages/arch/x86_64/`. It uploads the `.deb`, the portable binary, the Arch package and the Pages artifact.
- **Publish Arch repository:** deploys the pacman repository to GitHub Pages on pushes to `main`.
- **Windows:** builds the NSIS installer.

The Arch package is made from the same portable Linux binary as the `.deb`, so CI does not need Docker or an Arch container. Locally, `packaging/arch/PKGBUILD` still works with `makepkg` on Arch.
