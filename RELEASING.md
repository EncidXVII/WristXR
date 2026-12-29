# Releasing WristXR

## The repository page (once)

What search engines and assistants read first is the repository's own page, so it says what the README says:

1. **Name**: `WristXR` (GitHub redirects the old address after a rename).
2. **About**:
   - Description: `Free, open-source VR desktop overlay for SteamVR with a wrist clock: screens and windows in VR, laser pointer, VR keyboard, VRChat chatbox, Discord notifications. Windows and Linux. Under 0.1 ms GPU per frame.`
   - Topics (20 at most, most searched first; no competitor names): `vr`, `virtual-reality`, `pcvr`, `steamvr`,
     `openvr`, `steamvr-overlay`, `openvr-overlay`, `vr-overlay`, `desktop-overlay`, `vr-desktop`, `vr-keyboard`,
     `vrchat`, `vrchat-osc`, `meta-quest`, `valve-index`, `steam-frame`, `linux`, `wayland`, `linux-gaming`,
     `vr-tools`.
3. **Settings > General > Social preview**: upload `docs/img/og.png` (the card shown when the link is shared).
4. **Security**: turn on Private vulnerability reporting (`SECURITY.md` sends reports there) and Dependabot alerts.
5. Features: Issues on, Discussions on (Q&A, Show and tell), Wiki off.

## The update key (once)

The one-click update takes only packages signed with a key of ours. Until `packaging/update-key.pub` holds its public
half, WristXR links to the release page instead.

1. `cargo install rsign2`
2. `rsign generate -E -f -p packaging/update-key.pub -s <a place outside the repository>/wristxr-update.key`, with a
   password. Commit the `.pub` file.
3. Back up the secret key and its password offline. Never put it on GitHub, in CI or in the repository: it is what
   keeps a stolen GitHub account from reaching users. If it is lost, everyone has to download one version by hand.

## Each release

1. Everything committed, the changelog's top section dated, the version the same in every manifest.
2. The checks in [CONTRIBUTING.md](CONTRIBUTING.md) pass, and the build has been used in a headset.
3. Build the packages with the packaging scripts; each carries `LICENSE`, `NOTICE` and `THIRD_PARTY_NOTICES.md`.
4. Tag `vX.Y.Z` (annotated: `git tag -a vX.Y.Z -m "WristXR X.Y.Z"`) and push the tag: the `release` workflow builds the packages and their SHA-256 files. Publish them
   from your own account, with the changelog section as the notes:
   `gh run download <run id> -D assets`, sign each package (next step), then
   `gh release create vX.Y.Z assets/*/* --title "WristXR X.Y.Z" --notes-file notes.md`.
   To sign, in PowerShell; the comment (`-t`) must be the file's name, or WristXR refuses the update:

   ```powershell
   Get-ChildItem assets -Recurse -Include *.zip, *.tar.gz | ForEach-Object { rsign sign -s <secret key> -x "$($_.FullName).minisig" -t $_.Name $_.FullName }
   ```

   Then let the app's own update code take this computer's package, from the signature to the swap:

   ```powershell
   $env:WXR_PACKAGE = (Get-ChildItem assets -Recurse -Filter *windows-x64.zip).FullName; cargo test -p wxr-app signed_package -- --ignored
   ```
5. Check the README's download links and the app's update check against the new release.
6. In `flake.nix`, set `version` and each Linux file's `hash` (its `.sha256` in SRI form: `nix hash convert --hash-algo
   sha256 <hex>`), then push: the Nix workflow builds it.
