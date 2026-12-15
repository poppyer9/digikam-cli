# Standalone Rust CLI over wrapping digiKam's C++ libraries

We will build `digikam-cli` from scratch as a standalone Rust CLI (compiled as a static `musl` binary with bundled SQLite) rather than linking digiKam's C++ libraries or running containerized desktop digiKam. The primary NAS target is a 4 GB RAM TrueNAS appliance where ZFS ARC competes for memory and host packages are wiped across OS upgrades, so a single ~15–25 MB RAM static binary on a ZFS dataset fits far better than a Qt6/KF6/OpenCV/X11 stack.

## Considered Options

- **Link `libdigikamcore` + `libdigikamdatabase` in C++:** Guarantees 100% scanner parity, but drags in Qt6, KF6, Exiv2, ImageMagick, FFmpeg, and OpenCV — too heavy to build and run on a 4 GB TrueNAS appliance and slow to iterate on agent ergonomics.
- **Containerized digiKam (`linuxserver/digikam`):** Zero code to maintain, but requires 1–2 GB+ RAM for Qt/KDE/VNC and provides no headless CLI or agent automation.
- **Python + `rcw-2/python-digikamdb`:** Faster initial prototype, but `python-digikamdb` is alpha (v0.3.5) without scanning or split/merge, requires a host Python environment on TrueNAS, and cannot natively parse metadata across cores without external C wheels or `exiftool` overhead.

## Consequences

- We must stay compatible with digiKam's SQLite schema and `uniqueHash` v3 algorithm ourselves, validated against real desktop digiKam.
- We get a single zero-dependency binary usable identically on TrueNAS and desktop clients.
