# Implementation notes and attribution

The native ABI adapter and the session lease/worker plumbing adapt Project-Shinkirou's ShinkiEMU tilefix SDK example (revision 23640ce9fdeccaa7a630493a1a13b7d8776f4183), under MIT OR Apache-2.0. See LICENSE-MIT and LICENSE-APACHE. The ShinkiEMU SDK at the CoreKit revision pinned in Cargo.toml is GPL-3.0-only. See LICENSE-GPL-3.0.

Format references include Sebastian Hagen's e17p (https://github.com/uyjulian/e17p), the Infinity PSP translation tooling (https://github.com/DreamTrad/Infinity-PSP-TL), the MultimediaWiki ADX description and FFmpeg's ADX coefficient documentation and implementation. The reference projects are not bundled. No original game program, assets, scripts, fonts, save files or firmware are distributed here.

The native release is GPL-3.0-only. The packaging workflow generates Rust dependency notices and pinned sources from the build. FFmpeg is an external executable and is not distributed in this package.

Non-Windows builds embed Noto Sans JP for text fallback. See Resources/OFL-NotoSansJP.txt for its SIL Open Font License and attribution.
