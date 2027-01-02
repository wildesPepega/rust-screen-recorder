# Releasing

GitHub Actions builds the release archive from a tag (`.github/workflows/release.yml`).

1. Set the new version in `Cargo.toml`, run `cargo check` so `Cargo.lock` follows, and commit.
2. Tag the commit and push the tag:

   ```sh
   git tag v0.5.7
   git push origin v0.5.7
   ```

3. The workflow checks that the tag matches the version, runs `packaging/build-release.sh`, runs
   the tests in the same container and starts the finished program once. Then it puts
   `rust-screen-recorder-v<version>-x86_64-linux.tar.gz` and its `.sha256` file into a **draft**
   release of the tag.
4. Write the title and the notes in the draft and publish it. Until then `install.sh` and the
   updater still see the release before.

If a release for the tag already exists when you push it, the workflow adds the files to it
instead of making a draft. If that release is already published, the files are public as soon as
the build is done.

To build without releasing, start the workflow by hand (*Actions → Release → Run workflow*). The
files are then attached to the run as the artifact `release`.
