# Releases and CI

## Automated checks

| Workflow | Runs | Does |
|---|---|---|
| **CI** (`.github/workflows/ci.yml`) | Every push to `main` and every pull request | Builds the workspace on Windows, runs Clippy with warnings as errors, runs all tests |
| **Package** (`package.yml`) | By hand (*Actions › Package › Run workflow*), and for every `v*` tag | Builds the installer, portable zip and checksums on a clean machine; keeps them as the run's artifacts (publishes nothing) |
| **Wiki** (`wiki.yml`) | By hand | Publishes `docs/wiki/` to this wiki |
| **Dependabot** (`dependabot.yml`) | Monthly | Proposes updates to the GitHub Actions used |

The Rust crates are pinned on purpose (`idevice`, `windows`,
`ffmpeg-sys-next` follow Apple's protocols and FFmpeg's ABI) and are updated
by hand, with a test on a device.

CI downloads the FFmpeg 9.0 LGPL shared build pinned in
`packaging/ffmpeg.txt` (one dated BtbN build, checked by SHA-256, with
`packaging/get-ffmpeg.ps1`) and caches it; `build-release.ps1` refuses to
package any other FFmpeg files. To move to a newer build, change the
`url` and `sha256` there and run `get-ffmpeg.ps1 -Update` for the file
hashes. BtbN keeps its month-end builds; its daily ones are deleted. The
tests need no phone: they cover the parsing, layout and maths around it.

## Editing the wiki

Edit the pages in [`docs/wiki`](https://github.com/opit80/lumipane-iphone-mirroring/tree/main/docs/wiki)
and push to `main`, then run the Wiki workflow to publish them. Edits made on the wiki
website are overwritten by the next publish, so make them in the repository.
Page names are file names (`USB-and-Wi-Fi.md` is the page *USB and Wi-Fi*),
`_Sidebar.md` is the sidebar, and links between pages are `[Title](Page-Name.md)`, so that they work when
the pages are read in the repository.

## Making a release

1. **Version:** bump `version` in `crates/app/Cargo.toml` (Lumipane's version
   is the app crate's).
2. **Notes:** write `packaging/RELEASE_NOTES_x.y.z.md` (what's new,
   fixed, requirements, downloads).
3. **README / wiki:** update what changed.
4. **Build** (needs `cargo install cargo-about --features cli` and Inno Setup 6,
   `winget install JRSoftware.InnoSetup`):
   ```powershell
   powershell -ExecutionPolicy Bypass -File packaging\build-release.ps1
   ```
   It builds in the MSVC environment, stages exactly what ships (Lumipane,
   the FFmpeg DLLs it loads, the display driver, licences and notices), and
   writes `dist\Lumipane-Setup-x.y.z.exe`, `dist\Lumipane-x.y.z-portable.zip`
   and `dist\SHA256SUMS.txt`.
5. **Try it:** install the setup over the previous version, connect a phone.
6. **Commit and push**, then publish:
   ```powershell
   gh release create vX.Y.Z dist\Lumipane-Setup-X.Y.Z.exe dist\Lumipane-X.Y.Z-portable.zip dist\SHA256SUMS.txt `
     --target main --title "Lumipane X.Y.Z: …" --notes-file packaging\RELEASE_NOTES_X.Y.Z.md
   ```
   Installed copies offer it within a day. They look at the release marked
   *Latest*, its tag (`vX.Y.Z` exactly) and the file `Lumipane-Setup-X.Y.Z.exe`,
   so keep those names; pre-releases are never offered.

## What ships, and its licences

| Part | Licence |
|---|---|
| Lumipane | MIT |
| FFmpeg (`avcodec`, `avutil`, `swresample` DLLs, unmodified) | LGPL v3; see `FFMPEG-NOTICE.txt` in the package |
| Virtual Display Driver (`vdd\`, signed by SignPath) | MIT; see `vdd\LICENSE.txt` |
| Rust crates | Permissive; listed in `THIRD-PARTY-NOTICES.txt` (cargo-about) |

The driver files are byte-exact copies of the signed release (their catalog
covers the INF's exact bytes; `.gitattributes` stops Git from changing line
endings). Where they come from: [`packaging/vdd/README.md`](https://github.com/opit80/lumipane-iphone-mirroring/blob/main/packaging/vdd/README.md).
