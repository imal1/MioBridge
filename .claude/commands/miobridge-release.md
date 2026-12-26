# MioBridge Release

Create a checksum-covered CLI and Agent release after all gates pass.

## Steps

1. Align the root package, Bun workspace manifests and Cargo workspace version. Verify the CLI and Agent build defaults before setting a release override.
   ```bash
   release_version=$(bun -p "require('./package.json').version")
   for package in packages/frontend packages/core packages/e2e; do
     test "$(bun -p "require('./$package/package.json').version")" = "$release_version"
   done
   cargo check --locked --workspace
   test "$(cargo run --locked --quiet -p miobridge -- --version)" = "$release_version"
   test "$(cargo run --locked --quiet -p miobridge-agent -- --version)" = "$release_version"
   ```

2. Confirm that `main` is clean, pushed, and has successful `ci.yml` and
   `cli-systemd-e2e.yml` runs for the same commit.

3. Create and push the tag:
   ```bash
   release_version=$(bun -p "require('./package.json').version")
   git tag -a "v$release_version" -m "Release v$release_version"
   git push origin "v$release_version"
   ```

4. The tag push triggers release.yml. Watch the release build:
   ```bash
   RUN_ID=$(gh run list -w release.yml -L1 --json databaseId -q '.[0].databaseId')
   gh run watch $RUN_ID
   ```

5. After the release build succeeds, verify both CLI archives, both compressed
   Agent binaries, `install-agent.sh`, and `SHA256SUMS` are available on the GitHub Releases page.

6. Run `scripts/install.sh --version <version> --skip-setup` on a clean Linux
   host or rely on the successful release workflow installer/systemd gates.

7. Report the release URL, commit, checksums, and gate status.
