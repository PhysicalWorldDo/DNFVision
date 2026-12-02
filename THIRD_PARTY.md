# Third-party components

DNFVision application source uses the MIT license in `LICENSE`. The following
components retain their own licenses and notices; `licenses/` is included in the
portable distribution.

- SigLIP 2 Base image encoder, FP16 ONNX export: Apache-2.0. Base model:
  https://huggingface.co/google/siglip2-base-patch16-224 . Export revision:
  https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/tree/ba1f3b0843f24bc5417d38e19c37b287d719b2f4 .
  See `licenses/SigLIP2-LICENSE`.
- ONNX Runtime DirectML 1.22.0: Microsoft official NuGet package, MIT and
  bundled third-party notices. See `licenses/onnxruntime-*`.
- DirectML 1.15.4: Microsoft official NuGet package. See
  `licenses/directml-LICENSE.txt`, `directml-LICENSE-CODE.txt` and notices.
- Microsoft Visual C++ x64 application-local runtime files come from the
  official Visual Studio redistributable directory and are used under its
  redistributable terms.
- Inter font: SIL Open Font License 1.1, see `licenses/Inter-OFL.txt`.
- Statically linked BC7/BC7Prep codecs: see `licenses/BC7Prep-LICENSE.txt`,
  `licenses/CODEC_THIRD_PARTY_NOTICES.txt` and
  `crates/dnf-resource/THIRD_PARTY.md` for provenance and original notices.
- Vendored oozextract 0.5.5 declares MIT; the published upstream crate provides
  no separate license text. Its original notice is preserved in
  `licenses/oozextract-LICENSE-NOTICE.txt` and the source vendor directory.

The release contains derived search records, not original game NPK/IMG/PVF
files. Those resources remain external and are accessed read-only.
