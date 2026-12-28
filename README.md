# Shinki KID Engine

Experimental native core for ShinkiEMU, native ABI v4. The plugin
ID is `shinki.emu.kid-engine`. The shared library exposes `shinki.emu.kid-sc3` (kid-sc3, PC) and `shinki.emu.kid-bip` (kid-bip, PSP). The host selects the implementation before probing or opening a game.

Open your own Never7 Windows installation or the extracted PSP game
directory for Ever17 Premium (ULJM05437 1.01) or Never7 (ULJM05433
1.01 English patch). PSP detection needs Manager 0.8.1 or later. Direct ISO loading is unsupported.
Use a separate save profile. Original save interchange is unverified.

Known limits include missing PC images, some PSP visual differences,
and invalid dialogue offsets in two members of the tested English patch.
Movie playback requires KID_ENGINE_FFMPEG set to an absolute path to a
trusted FFmpeg executable before starting Manager. Do not use a decoder
from an untrusted game folder. No game files or FFmpeg are included.

CoreKit targets Windows and Linux x64, macOS and Android arm64/x64,
and iOS and OpenHarmony arm64. The latter two produce signed-host inputs
for Manager assembly. Building a target does not establish game compatibility.
Windows retains WIC, GDI and Media Foundation. Other native targets use
the game font or Noto Sans JP, and portable image and audio decoders.
The portable path also decodes 8-bit JPEG XR with alpha. Unsupported CPS images retain the existing missing-image behavior. Movies using
an external FFmpeg executable are intended for desktop hosts.

Both logical cores expose the optional `shinki.emu.vfs` v1 browser for
native directories and read-only file trees. SC3 indexes LNK banks and
BIP indexes AFS banks. Unnamed members retain their numbered position.
Raw reads use the game loader's bytes, including LND expansion. Image
and audio conversion use the existing decoders. PC BIP resources support PNGFILE2
base planes and PNGFILE3 title textures. See [PC startup coverage](docs/coverage/pc-bip.md).
A resource match alone does not establish a playable script.

Run `cargo test --locked --lib vfs` for synthetic archive tests. To include
local media checks, set `KID_SC3_ROOT` and `KID_BIP_ROOT` to game directories
and append `-- --include-ignored`.

Build with cargo build --locked --release --lib. Run cargo test --locked.
Sample-dependent tests require local inputs. Kira submits stereo 48 kHz
PCM to Manager. For headless playback select --audio-device nullaudiodevice.
When no output service is present the mixer runs on a clocked null sink.

GPL-3.0-only. See LICENSE-GPL-3.0 and THIRD_PARTY_NOTICES.md.

## Rendering

On native hosts that expose the Manager GPU scene service, KID submits
SC3 backgrounds and actors, and ordinary BIP layers and title artwork, as
independent textures. The requested raster size can reach 4096 × 4096.
Resource filtering is optional and applies to eligible individual uploads.
Text, menus, masks and non-sprite effects remain at guest resolution, and
raster-only frames (such as movies) are never submitted for asset filtering.

The VM keeps its original 800 × 600 or 480 × 272 CPU surface for snapshots
and input. Without the GPU service, and on Web, presentation uses the native
CPU path. Clicks in the letterbox do not activate choices.
