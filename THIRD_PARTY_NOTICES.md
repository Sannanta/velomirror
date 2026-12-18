# Third-Party Notices

VeloMirror incorporates the following open-source components:

## PlayFair (FairPlay SAPv3)
- Location: `crates/velomirror-ios-airplay/third_party/playfair/`
- Source provenance: `FDH2/UxPlay` (`lib/playfair/`)
- License: **GNU General Public License v3.0 (GPL-3.0)** — full text included at `crates/velomirror-ios-airplay/third_party/playfair/LICENSE.md`.
- Purpose: Required for iOS AirPlay Screen Mirroring FairPlay SAPv3 `/fp-setup` handshake and `SETUP` `ekey` decryption on real iPhone/iPad devices.

## OpenH264
- Location: Linked via the `openh264` crate (`BSD-2-Clause`).
- Purpose: Zero-dependency built-in H.264 Annex-B video decoding fallback when FFmpeg hardware decoding is unavailable.
