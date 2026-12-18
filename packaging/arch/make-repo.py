#!/usr/bin/env python3
"""Build a pacman repository folder from a package and its .PKGINFO sidecar.

Usage: make-repo.py <repo-dir> <pkg.tar.zst> <PKGINFO-file>
"""
import hashlib
import io
import sys
import tarfile
from pathlib import Path


def main() -> int:
    if len(sys.argv) != 4:
        print("usage: make-repo.py <repo-dir> <pkg.tar.zst> <PKGINFO>", file=sys.stderr)
        return 2

    repo_dir = Path(sys.argv[1])
    pkg = Path(sys.argv[2])
    sidecar = Path(sys.argv[3])
    if not pkg.is_file():
        print(f"Package not found: {pkg}", file=sys.stderr)
        return 1
    if not sidecar.is_file():
        print(f"PKGINFO not found: {sidecar}", file=sys.stderr)
        return 1

    repo_dir.mkdir(parents=True, exist_ok=True)

    text = sidecar.read_text()
    head, _, file_list = text.partition("%FILES%\n")
    fields: dict[str, list[str]] = {}
    for line in head.splitlines():
        if " = " not in line:
            continue
        key, value = line.split(" = ", 1)
        fields.setdefault(key, []).append(value)

    name = fields["pkgname"][0]
    version = fields["pkgver"][0]
    builddate = fields.get("builddate", ["0"])[0]
    files = [line for line in file_list.splitlines() if line.strip()]

    pkg_resolved = pkg.resolve()
    for old in repo_dir.glob("*.pkg.tar.zst"):
        if old.resolve() != pkg_resolved:
            old.unlink()
    for pattern in (f"{name}.db*", f"{name}.files*"):
        for old in repo_dir.glob(pattern):
            old.unlink()

    target = repo_dir / pkg.name
    data = pkg.read_bytes()
    target.write_bytes(data)

    desc_parts: list[list[str]] = [
        ["%FILENAME%", pkg.name],
        ["%NAME%", name],
        ["%BASE%", fields.get("pkgbase", [name])[0]],
        ["%VERSION%", version],
        ["%DESC%", fields.get("pkgdesc", [""])[0]],
        ["%CSIZE%", str(len(data))],
        ["%ISIZE%", fields.get("size", ["0"])[0]],
        ["%MD5SUM%", hashlib.md5(data).hexdigest()],
        ["%SHA256SUM%", hashlib.sha256(data).hexdigest()],
        ["%URL%", fields.get("url", [""])[0]],
        ["%LICENSE%"] + fields.get("license", []),
        ["%ARCH%", fields.get("arch", ["x86_64"])[0]],
        ["%BUILDDATE%", builddate],
        ["%PACKAGER%", fields.get("packager", [""])[0]],
    ]
    if fields.get("depend"):
        desc_parts.append(["%DEPENDS%"] + fields["depend"])
    desc = "".join("\n".join(part) + "\n\n" for part in desc_parts)
    files_content = "%FILES%\n" + "\n".join(files) + "\n"

    entry = f"{name}-{version}"

    def write_tar_gz(dest: Path, arcname: str, content: str) -> bytes:
        blob = io.BytesIO()
        with tarfile.open(fileobj=blob, mode="w:gz") as tar:
            info = tarfile.TarInfo(arcname)
            raw = content.encode()
            info.size = len(raw)
            info.mtime = int(builddate) if builddate.isdigit() else 0
            info.mode = 0o644
            tar.addfile(info, io.BytesIO(raw))
        result = blob.getvalue()
        dest.write_bytes(result)
        return result

    db_tar_gz = repo_dir / f"{name}.db.tar.gz"
    db_data = write_tar_gz(db_tar_gz, f"{entry}/desc", desc)
    (repo_dir / f"{name}.db").write_bytes(db_data)

    files_tar_gz = repo_dir / f"{name}.files.tar.gz"
    files_data = write_tar_gz(files_tar_gz, f"{entry}/files", files_content)
    (repo_dir / f"{name}.files").write_bytes(files_data)

    print(f"Repository: {repo_dir}")
    print(f"Package:    {target.name}")
    print(f"Database:   {db_tar_gz.name}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
