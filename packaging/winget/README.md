# winget manifests

Three files for `cwam.k9rs` (schema 1.6.0): `version`, `defaultLocale` and
`installer`. The installer points at the portable zip that cargo-dist publishes
for `x86_64-pc-windows-msvc`. The zip is flat (`k9rs.exe` at its
root, unlike the tarballs), which is why `NestedInstallerFiles` names `k9rs.exe`.

To publish after a release is tagged (see docs/RELEASING.md):

1. Copy the three files to a new `manifests/c/cwam/k9rs/<version>/` folder in a
   fork of `microsoft/winget-pkgs`, or let `wingetcreate update cwam.k9rs --version <v> --urls <zip-url>` write them.
2. Put the real SHA-256 of the zip in `InstallerSha256`
   (`k9rs-x86_64-pc-windows-msvc.zip.sha256` on the release page).
3. Validate: `winget validate <folder>` and `winget install --manifest <folder>` on Windows.
4. Open the pull request against `microsoft/winget-pkgs`.

Not validated: no Windows machine or winget here. The roadmap cites #1697 for
winget.
