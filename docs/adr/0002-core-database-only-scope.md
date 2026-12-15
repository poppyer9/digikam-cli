# Scope strictly to digiKam's Core Database (`digikam4.db`)

`digikam-cli` manages only digiKam's Core Database (`digikam4.db`) and does not build, modify, or merge `thumbnails-digikam.db`, `recognition.db` (face DNN embeddings), or `similarity.db` (Haar wavelet matrices). On a 4 GB NAS, generating PGF wavelet thumbnails, Haar matrices, and OpenCV face embeddings is CPU/RAM-prohibitive and tightly coupled to digiKam's internal binary formats and ML weights.

## Consequences

- Desktop digiKam generates thumbnails lazily on scroll without rescanning `digikam4.db`, and existing `thumbnails-digikam.db` files still survive relocation and `Images.id` remapping because thumbnail lookup checks `UniqueHashes (uniqueHash, fileSize)` before file paths.
- Face detection and similarity indexing remain desktop digiKam responsibilities, though `digikam-cli` can still query and organize people tags already stored in `digikam4.db` (`Tags` and `ImageTagProperties`).
- Exact duplicate detection is still available natively via `(uniqueHash, fileSize)`.
