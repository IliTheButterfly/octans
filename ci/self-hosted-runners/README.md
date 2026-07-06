# octans self-hosted GPU runners (Linux)

Ephemeral GitHub Actions runners for `IliTheButterfly/octans`, running as
disposable Jobs in the **`ili`** namespace of the **aether** cluster. Designed so
the shared GPU is held **only while a CI job is actually running** — the cluster
idles at zero runners and spins one up on demand.

Windows GPU CI is deliberately out of scope here; it needs a KubeVirt VM with GPU
passthrough and is tracked as a later phase.

## How it works

```
GitHub (octans)  ──queued job [self-hosted,linux,gpu]──►  dispatcher (always-on, no GPU)
                                                              │  polls Actions API every 10s
                                                              ▼
                                             creates a batch/Job in `ili`
                                                              │
                                                              ▼
                                    runner pod: nvidia.com/gpu=1, JIT/ephemeral
                                    ./run.sh --jitconfig … → runs ONE job → exits
                                                              │
                                                              ▼
                                    Job finishes → k8s TTL-reaps it → GPU freed
```

- **Dispatcher** ([dispatcher/dispatcher.py](dispatcher/dispatcher.py)) — the only
  always-on piece (~50–128Mi, no GPU). Polls GitHub for queued jobs whose labels
  ⊇ `MATCH_LABELS`, and creates up to `MAX_RUNNERS` ephemeral runner Jobs.
- **Runner image** ([runner/Dockerfile](runner/Dockerfile)) — CUDA devel base +
  Rust toolchain + Actions runner. Registered just-in-time (JIT), so it takes
  exactly one job then deregisters and exits. No long-lived credential in the pod.
- **Scale-to-zero** — no queued job ⇒ no runner Job ⇒ no GPU claimed. Finished
  Jobs self-delete via `ttlSecondsAfterFinished`; `activeDeadlineSeconds` (90 min)
  is a safety cap so a hung job can never pin the GPU.

Everything is **namespaced** — no CRDs, no cluster-scoped access. `MAX_RUNNERS=1`
bounds concurrent GPU use to a single card until the sharing mode is confirmed.

## One-time setup

### 1. Credentials — GitHub App (recommended) or PAT

Both need repo **Administration: Read & write** (to mint runner JIT config) and
**Actions: Read**. App mode issues short-lived tokens and is preferred.

```bash
cp k8s/secret.example.yaml k8s/secret.yaml
$EDITOR k8s/secret.yaml          # fill PAT *or* the three App fields
kubectl --context aether apply -f k8s/secret.yaml
rm k8s/secret.yaml               # do not commit
```

### 2. Build & push images

The cluster must be able to pull these. GHCR shown; make the packages public or
create a `docker-registry` pull secret in `ili` and set `IMAGE_PULL_SECRET`.

```bash
docker build -t ghcr.io/ilithebutterfly/octans-linux-gpu-runner:latest runner
docker build -t ghcr.io/ilithebutterfly/octans-runner-dispatcher:latest dispatcher
docker push ghcr.io/ilithebutterfly/octans-linux-gpu-runner:latest
docker push ghcr.io/ilithebutterfly/octans-runner-dispatcher:latest
```

### 3. Deploy the dispatcher

```bash
kubectl --context aether apply -f k8s/rbac.yaml
kubectl --context aether apply -f k8s/config.yaml
kubectl --context aether apply -f k8s/dispatcher.yaml
kubectl --context aether -n ili logs deploy/octans-runner-dispatcher -f
```

### 4. Trigger CI

Run the **GPU CI** workflow (`.github/workflows/gpu.yml`) via *Actions →
Run workflow*, or push a change under `crates/`. Within ~10s the dispatcher
should create an `octans-gpu-*` Job; watch it:

```bash
kubectl --context aether -n ili get jobs,pods -l app=octans-gpu-runner -w
```

## When GPU CI runs (and how to trigger it on a PR)

To keep the shared GPU free, `gpu.yml` does **not** claim a runner on every PR.
It runs when:

| Trigger | Runs the GPU job? |
| --- | --- |
| Manual **Run workflow** (`workflow_dispatch`) | always |
| Push to `main` touching `crates/**`, `Cargo.*`, or `gpu.yml` | always |
| Pull request | **only if the PR carries the `gpu-ci` label** |

So the "GPU CI" status check appears on every PR but stays **skipped** (neutral,
no runner, no GPU) unless you opt in. To exercise the self-hosted runner on a PR,
add the label — the `labeled` event kicks the run off immediately:

```bash
gh pr edit <number> --add-label gpu-ci      # create the label once if missing:
                                            # gh label create gpu-ci -c FBCA04 \
                                            #   -d "Run self-hosted GPU CI on this PR"
```

Remove the label (or just don't add it) to skip GPU CI on routine PRs. When a
real GPU-gated test suite exists, consider also auto-triggering on the relevant
crate paths so those PRs never rely on someone remembering the label.

## Before first real GPU run — confirm the sharing mode

`neon` has one shared GPU. Requesting `nvidia.com/gpu: 1` assumes the NVIDIA
device plugin advertises it (time-sliced or whole-card). Verify with node access:

```bash
kubectl --context admin@aether get node neon -o json \
  | jq '.status.allocatable | with_entries(select(.key|test("nvidia|gpu";"i")))'
```

If it's whole-card only, keep `MAX_RUNNERS=1` and expect CI to queue behind other
GPU workloads. If it's time-sliced/MIG, `MAX_RUNNERS` can go higher and `GPU_COUNT`
can request a slice. Windows-via-passthrough would take the whole card and is
mutually exclusive with container GPU use — handled in the later Windows phase.

## Tuning

All knobs live in [k8s/config.yaml](k8s/config.yaml): `MAX_RUNNERS`, `GPU_COUNT`,
`POLL_INTERVAL`, `JOB_TTL_SECONDS`, `JOB_DEADLINE_SECONDS`, CPU/mem requests, and
`RUNNER_IMAGE`. Re-apply the ConfigMap and restart the dispatcher to pick up
changes: `kubectl --context aether -n ili rollout restart deploy/octans-runner-dispatcher`.

## Caching

`ili` storage is local-path RWO on a single node and runners are ephemeral, so
there is no shared build cache by default. Rust builds re-fetch/re-compile each
run. If that gets painful, add `actions/cache` (GitHub-hosted backend, no cluster
storage) or `sccache` against an in-cluster MinIO — not wired up in this MVP.
