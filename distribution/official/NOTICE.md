# Official Wasm dependency notices

Original license/copyright files copied without editing from the exact cached crates listed in the pinned Node source Cargo.lock. provenance.json records the copied file hashes. Runtime dependencies are serde, serde_core, serde_json, itoa, memchr and zmij. The derive/procedural-macro build dependencies are also included for provenance. These files apply to their respective third-party components and do not assign a new license to the DIY_IME2 / DIY_IME2_node project itself.

Source and exact dependency checksums: https://github.com/pitapa79/DIY_IME2_node/blob/ed6c97cd8bc22a2a26b4bc71c141fbc4f20e936e/Cargo.lock . Preserve this directory when distributing the compiled official module. Additional native/application runtime components have their own notices in the complete application bundle.

The per-Node bundle (packages/, #291) is built from https://github.com/pitapa79/DIY_IME_node/blob/8b14ef4f4b952b9d041397cdb324b4ffb3a125d9/Cargo.lock , which pins the same versions of these crates; the copied files above apply to it unchanged. The bundled experimental.text-unicode-normalize package (#326) additionally contains unicode-normalization (including data under the Unicode license) and tinyvec; their files come from the pinned optional-nodes artifact of the same Node source.
