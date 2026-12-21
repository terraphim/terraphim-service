#!/usr/bin/env bash
# Release train 3.1.1, train-3.1 branch only (owner decision (a),
# terraphim/terraphim-ai#3720). Stands in for this repository's package steps,
# which cannot run before the train publishes. The release merge into main
# restores them; `train-check --release` fails until it has.
set -euo pipefail
cat <<'MSG'
train-gate-pointer: this branch (train-3.1) replaces the package steps of this
repository's native-ci:
  - cargo package --registry terraphim-mirror -p ... (every published crate)
  - bash -c 'python3 scripts/check-packaged-consumer.py'
Why: cargo package ignores [patch], so the =3.1.1 release-train dependencies
cannot resolve until the train publishes them.
Where the check runs instead: train-gate, the release-train integration gate
(terraphim-ai#3720), in terraphim/terraphim-release-train:
https://git.terraphim.cloud/terraphim/terraphim-release-train
It packages every train crate (this repository's included) from clean
train-3.1 trees, unpacks the .crate files into a directory source, and builds
each crate and one consumer of all of them offline from those bytes. It is run
by the release owner across every train repo, not by this native-ci; nothing
on this branch's own CI checks the packaged crates.
The [[package_step]] entries in release-train.toml list what is replaced.
MSG
