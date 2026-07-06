#!/usr/bin/env bash
# Runs a single job as an ephemeral, just-in-time (JIT) registered runner, then
# exits. The dispatcher hands us $JITCONFIG (from GitHub's generate-jitconfig
# endpoint); JIT runners auto-deregister on exit, so there is no cleanup token
# and no long-lived credential inside this pod.
set -euo pipefail

if [[ -z "${JITCONFIG:-}" ]]; then
  echo "FATAL: JITCONFIG env is empty; the dispatcher must inject it." >&2
  exit 1
fi

echo "octans-runner: starting ephemeral JIT run on $(hostname)"
nvidia-smi -L || echo "WARN: nvidia-smi failed — GPU not visible to this pod" >&2

# --jitconfig implies --ephemeral: the runner takes exactly one job and exits.
exec ./run.sh --jitconfig "${JITCONFIG}"
