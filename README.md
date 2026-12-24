# KID Engine

Experimental Windows x64 core for ShinkiEMU, native ABI v4. The plugin
ID is `shinki.emu.kid-engine`. The engine family is `kid-engine`.

Open your own Never7 Windows installation or the extracted PSP game
directory for Ever17 Premium (ULJM05437 1.01) or Never7 (ULJM05433
1.01 English patch). PSP detection needs Manager commit 54655344 or
a later build containing that probe. Direct ISO loading is unsupported.
Use a separate save profile. Original save interchange is unverified.

Known limits include missing PC images, some PSP visual differences,
and invalid dialogue offsets in two members of the tested English patch.
Movie playback requires KID_ENGINE_FFMPEG set to an absolute path to a
trusted FFmpeg executable before starting Manager. Do not use a decoder
from an untrusted game folder. No game files or FFmpeg are included.

Build with Rust on Windows using cargo build --locked --release --lib.
Run cargo test --locked. Sample-dependent tests require local inputs.
The headless-null feature is for device-free validation only.

GPL-3.0-only. See LICENSE-GPL-3.0 and THIRD_PARTY_NOTICES.md.
