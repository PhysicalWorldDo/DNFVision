# dnf-resource

Rust read-only NPK directory parsing and on-demand cropped IMG decoding.
BC7/BC7Prep use a statically compiled portable C++ codec; Oodle uses vendored
Rust oozextract. No Python, Go process, game DLL or NPK writer is used.

Supported: NPK directory XOR names, CP949/EUC-KR or UTF-8 names, directory
SHA-256/range validation; IMG V1/V2/V4/V5/V6; raw/zlib ARGB1555/4444/8888,
LINK frames with cycle/bounds validation, V4/V6 zlib indexed frames with explicit
palette selection (default zero); V5 direct-pixel and DDS atlases using
DXT1/DXT3/DXT5 (BC1/BC2/BC3), BC7 or BC7Prep with zlib/Oodle outer
compression. Geometry preserves offsets and full canvas.

Not yet supported: direct-frame DXT, nonzero V5 atlas rotation and unknown formats.
These return `Error::Unsupported`; they never produce a substitute image.
Limits: 65,535 NPK entries / IMG frames, 512 MiB per encoded IMG, 64 Mi pixels
per decoded frame. Archive directories are loaded without IMG payloads;
`NpkArchive::read_img` loads one IMG and `Img::decode_frame` decodes one frame.

`enumerate_frames(path)` is strict: an unsupported IMG fails the call, and total
enumeration is limited to one million frames. Use `enumerate_frames_with_limit`
for an explicit lower or higher count budget.
For partial indexing use `NpkArchive::entries`, `read_img`, and `Img::frames`,
recording individual IMG/frame errors and reporting the number skipped.
`decode_frame` returns the cropped RGBA image, not a composited full canvas.

The format reference is the local dnf-db-reader skill's `resources-img-npk.md`
and its Go format reader. Third-party codec provenance and license notices are
preserved under `vendor/texture/codec` and `vendor/oozextract`.
The decoder has synthetic golden tests plus an opt-in single-client-archive
test (`DNFVISION_TEST_NPK`, run with `--ignored --nocapture`); coverage must be
verified against the intended client's own resources.

Generate clearly labeled synthetic NPK + PNG references for UI verification:

```text
cargo run -p dnf-resource --example generate_fixtures -- <explicit-output-directory>
```
