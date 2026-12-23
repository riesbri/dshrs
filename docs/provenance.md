# Provenance

## Adapted material

- **New-session whale.** The [DeepSeek Harness home background](https://github.com/deepseek-ai/deepseek-harness/tree/22a53e17f6b4c38096bfa655da76c46f2f9887b3/packages/client/ui-brand-official#understand-the-implementation) supplies the breach frames, not a logo. [NOTICE](../NOTICE) records the source atlas, hash, modifications and MIT license. To regenerate `src/whale/breach.bin`, run `python3 scripts/pack-whale.py` with the [pinned packages](testing.md#against-the-pinned-harness) installed and `dwebp` on `PATH`. Neither is needed to build or run dshrs.
- **Work bridge.** Helper logic and lifecycle patterns in `src/bridge/dshrs-bridge.mjs` come from the MIT-licensed [dshline](https://github.com/riesbri/dshline/tree/4bf8a200718ee43b1f186dabe292c6fe9452b6c6). [NOTICE](../NOTICE) records the commit, files, hashes, modifications and license.
- **Palettes.** `src/theme.rs` ports dshline's color palettes (Tide, Ember, Paper, High contrast).

## References

These are behavioural references, separate from the material listed above.

- **[DeepSeek Harness](https://github.com/deepseek-ai/deepseek-harness/tree/22a53e17f6b4c38096bfa655da76c46f2f9887b3)**, at the pinned version: the runtime and its protocol. The custom provider editor follows its Models page and provider guide, and inline diffs follow the diff metadata it records.
- **[dshline's Rust renderer](https://github.com/riesbri/dshline/tree/c7e1179338106fc28f95dc1a2a195a8c7483beaa/crates/dshline-renderer)**: presentation primitives.

## Dependencies

Release archives carry `THIRD-PARTY-LICENSES`, the licence texts of every Rust crate linked into the binary and of the Rust standard library. `scripts/third-party-licenses.py` writes it at build time. `distribution/licenses/` holds upstream texts for crates published without one:

| File | Source |
| --- | --- |
| `objc2.txt` | `LICENSE-MIT.txt` in [madsmtm/objc2](https://github.com/madsmtm/objc2/blob/ee9a7ada2131f5944b8750428e265c15632f2a19/LICENSE-MIT.txt) |
| `dasp_sample.txt` | `LICENSE-MIT` in [RustAudio/sample](https://github.com/RustAudio/sample/blob/97c3bb9b2363c0b46ac1633858bf1054fd02a980/LICENSE-MIT) |

## Adding material

Before importing anything, record its source commit, path, file hash, license and your modifications in [NOTICE](../NOTICE), and keep its notices with the imported code. Do not copy release credentials, publishing workflows or native build artifacts.
