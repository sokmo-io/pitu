# Release Pitu

Pitu and `pitu-http` share one version, one tag and one GitHub release.
Replace `X.Y.Z` with the version throughout.

## Prepare a pull request

1. In [CHANGELOG.md](../CHANGELOG.md), move the changes under
   `## [X.Y.Z] - YYYY-MM-DD`. Use the release date. Leave `## Unreleased` above it.
2. Set `version` under `[workspace.package]` in [Cargo.toml](../Cargo.toml).
   Every member inherits it or matches it. One with `publish = false`, such as
   `bench`, keeps its own.
   Update the version requirements for local crates. Check the separate
   workspaces in `fuzz` and `http3-proof` too. Refresh each `Cargo.lock`
   and check that only the intended versions changed.
3. Follow the [editor schema steps](../CONTRIBUTING.md#propose-a-change) for the new version.
4. From the repository root, run `python3 tests/release/check.py vX.Y.Z`
   with Python 3.11 or later. Include the manifests, lockfiles, schema and
   changelog in the pull request. Wait for review and CI before merging.

## Tag and publish

1. On `main`, check that the release commit passed CI. Create one annotated
   tag `vX.Y.Z` on that commit and push just that tag.
2. Wait for **Check release** to pass. It only reads the release files.
3. On GitHub, create a release from the existing tag. Use the dated
   changelog entry for the notes. Always include a section headed
   `## pitu-http`. If nothing changed there, write “No changes.”
   For each change that applies only with `visitor_engine = "pitu-http"`,
   say so in that item. Publish the release.
