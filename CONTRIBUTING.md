# Contributing

Changes reach `main` through pull requests only; direct pushes are blocked.

1. Branch from `main` and commit there.
2. Add or update tests for what you changed. Unit tests sit next to the code; tests of the `imhof`
   command are in `crates/imhof-cli/tests/`.
3. Note user-visible changes under **Unreleased** in [CHANGELOG.md](CHANGELOG.md).
4. Run what CI runs:

   ```bash
   cargo fmt --all --check
   cargo clippy --workspace --all-targets --locked -- -D warnings
   cargo test --workspace --locked
   ```

5. Open a pull request. It can be merged once the **Lint** and **Test** checks pass.

Releases follow the same path: the version bump is a pull request, and the `vX.Y.Z` tag goes on
`main` after it is merged. Merging to `main` also rebuilds the [demo](https://mapgrove.github.io/imhof/).
