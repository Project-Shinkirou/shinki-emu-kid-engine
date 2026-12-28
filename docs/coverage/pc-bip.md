# PC BIP startup coverage

## Sample

R11-PC is a local Chinese Windows installation of Remember11. The original build and translation revision are unknown. Baseline 1cc5f67, Windows x64. No executable, translation data or saves are distributed.

## Evidence and branches

| ID | Condition | Observed behavior and implementation |
|---|---|---|
| R11-01 | Root or File directory | The shared BIP probe checks file.dir and UI member names. An empty script bank requires BIP members in two independent graphics banks. Neither init.bin nor a PC audio bank is required. The VFS indexes both layouts. |
| R11-02 | PC UI texture | The existing LZSS decoder expands T2P and TITLE.BIP. Paragraph offsets select TIM2 members. PNGFILE3 contains a cropped PNG and a destination rectangle. The title resource test decoded six members. |
| R11-03 | PC title background | The sample has no init background IDs. The loader reads TT_BG0.T2P from etc.afs as the provisional default. The choice of variant in the original program is unverified. |
| R11-04 | EMUARC__ atlas | PNGFILE2 records carry a crop within each tile. Base planes for BG, EV and CHR passed sample checks. Expression overlays and original draw timing are unverified. |
| R11-05 | Empty script bank | The handheld player cannot obtain its first scene. The native open callback reports KID_PC_SCRIPT_UNAVAILABLE. The resource tests call the loaders directly. No VM command, entry index or story branch has been verified for this edition. |

## Comparison

The handheld build uses a populated script archive, init directory, GIM sheets and indexed atlas planes. The PC build uses a different texture representation. The two Windows executables have standard PE resources for the application UI. No standalone scenario archive was identified there. The role of dfe and the additional data after the second executable's PE sections remains unknown. The presence of these files does not prove an edition-specific transformation. No Luau recipe is justified without a reproducible source-to-script mapping.

## Verification

Run cargo test --locked --lib -- pc_startup pc_png --include-ignored with KID_BIP_ROOT set to the PC installation containing File. The local run passed all three checks. The Manager DLL consumer enumerated 31,966 combined view entries and sampled six conversions. Headless with --audio-device nullaudiodevice stopped at R11-05 before rendering. The original executables were not run. This is resource support only.
