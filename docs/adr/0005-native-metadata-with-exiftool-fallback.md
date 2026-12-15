# Native Rust metadata extraction with optional ExifTool fallback

During `scan`, `digikam-cli` parses common photo, video, and XMP sidecar formats (JPEG, TIFF, PNG, HEIF/AVIF, MP4/MOV, `.xmp`) natively in Rust across worker threads, and invokes a persistent `exiftool -stay_open` worker only as an optional fallback for RAW or unsupported formats.

## Considered Options

- **Require `exiftool` for all files:** Simpler implementation, but caps throughput at ~50–150 files/sec per worker and introduces a mandatory Perl/ExifTool dependency on TrueNAS.
- **Native Rust only:** Zero external dependencies, but leaves gaps on proprietary RAW formats and obscure video container tags.

## Consequences

- The static binary runs on a bare TrueNAS appliance with zero external dependencies and achieves fast multi-core scans on common formats.
- Any file whose metadata needs deeper parsing later can either be rescanned with `exiftool` present or reloaded inside desktop digiKam via *Item / Album → Reread Metadata From File(s)*.
