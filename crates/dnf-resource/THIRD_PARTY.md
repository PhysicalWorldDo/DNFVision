# Decoder provenance

`vendor/texture` is the portable texture decoder already integrated in the local
DNFAuraplay dnflib: scalar BC7 from bcdec (MIT) and BC7Prep inverse transform
adapted from CUE4Parse (Apache-2.0) through the dnf-db-reader Go implementation.
Original copyright/license notices are preserved under `vendor/texture/codec`.
The source adapter is unchanged except for a tiny allocator-release function;
its `dnflib.h` is replaced with the error-code-only declarations it uses.

`vendor/oozextract` is oozextract 0.5.5 (MIT), upstream commit
`b5b43a275a3f34c48b8ea92b3ac7588bb793fa94`, with the already documented bounds
and block-offset fixes from the local DNFAuraplay integration. See its
`UPSTREAM.txt` and `LICENSE-NOTICE.txt`. This crate builds only synchronous
decompression and does not bundle a game-provided Oodle DLL.

NPK/IMG directory and frame parsing are implemented in Rust using the current
dnf-db-reader format reference. No NPK writer/repacker API is exposed.
