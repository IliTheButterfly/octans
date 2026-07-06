#!/usr/bin/env python3
"""octans self-hosted runner dispatcher.

A tiny always-on, GPU-free controller that lives in the `ili` namespace. It
polls GitHub for queued Actions jobs that target our runner labels and, for each
one, creates an ephemeral runner Job (one pod, one GPU, one CI job, then gone).
Kubernetes reaps finished Jobs via ttlSecondsAfterFinished, so the GPU is held
only for the duration of an actual job and the cluster idles at zero runners.

Everything here uses namespaced resources only (batch/Jobs) — no CRDs, no
cluster-scoped access. Auth is a GitHub App (preferred) or a PAT with repo
Administration:write (needed to mint runner registration/JIT config).
"""
import base64
import logging
import os
import sys
import time
import uuid

import requests
from kubernetes import client, config

log = logging.getLogger("dispatcher")

API = "https://api.github.com"


def env(name, default=None, required=False):
    v = os.environ.get(name, default)
    if required and not v:
        log.fatal("missing required env %s", name)
        sys.exit(1)
    return v


class Settings:
    def __init__(self):
        self.owner = env("GITHUB_OWNER", required=True)
        self.repo = env("GITHUB_REPO", required=True)
        self.namespace = env("NAMESPACE", "ili")
        # A job must request ALL of these labels to be served by us. This is the
        # discriminator that keeps us from grabbing, say, future windows jobs.
        self.match_labels = set(
            l.strip() for l in env("MATCH_LABELS", "self-hosted,linux,gpu").split(",") if l.strip()
        )
        # Labels the runner registers with (superset of match_labels is fine).
        self.runner_labels = env("RUNNER_LABELS", "self-hosted,linux,gpu")
        self.max_runners = int(env("MAX_RUNNERS", "1"))
        self.gpu_count = env("GPU_COUNT", "1")
        self.runner_image = env("RUNNER_IMAGE", required=True)
        self.image_pull_secret = env("IMAGE_PULL_SECRET", "")
        self.poll_interval = int(env("POLL_INTERVAL", "10"))
        self.job_ttl = int(env("JOB_TTL_SECONDS", "120"))
        self.job_deadline = int(env("JOB_DEADLINE_SECONDS", "5400"))  # 90 min GPU safety cap
        # Circuit breaker: if runners die faster than they take jobs (e.g. a
        # deprecated/broken runner image), refuse to keep spawning — otherwise
        # we churn the GPU indefinitely. Caps spawns per rolling window.
        self.circuit_window = int(env("CIRCUIT_WINDOW_SECONDS", "600"))
        self.circuit_max = int(env("CIRCUIT_MAX_SPAWNS", "8"))
        self.cpu_request = env("RUNNER_CPU_REQUEST", "1")
        self.mem_request = env("RUNNER_MEM_REQUEST", "2Gi")
        self.cpu_limit = env("RUNNER_CPU_LIMIT", "8")
        self.mem_limit = env("RUNNER_MEM_LIMIT", "16Gi")
        self.label_selector = "app=octans-gpu-runner"


class GitHubAuth:
    """Yields a token valid for the Actions/Administration API.

    App mode returns short-lived installation tokens (cached until ~expiry);
    PAT mode returns the PAT verbatim.
    """

    def __init__(self):
        self.pat = env("GITHUB_PAT")
        self.app_id = env("GITHUB_APP_ID")
        self.install_id = env("GITHUB_APP_INSTALLATION_ID")
        self.private_key = env("GITHUB_APP_PRIVATE_KEY")
        self._cached = None
        self._cached_exp = 0
        if not self.pat and not (self.app_id and self.install_id and self.private_key):
            log.fatal("provide GITHUB_PAT or GITHUB_APP_ID+INSTALLATION_ID+PRIVATE_KEY")
            sys.exit(1)

    def token(self):
        if self.pat:
            return self.pat
        now = int(time.time())
        if self._cached and now < self._cached_exp - 60:
            return self._cached
        import jwt  # PyJWT; only needed in App mode

        assertion = jwt.encode(
            {"iat": now - 60, "exp": now + 540, "iss": self.app_id},
            self.private_key,
            algorithm="RS256",
        )
        r = requests.post(
            f"{API}/app/installations/{self.install_id}/access_tokens",
            headers={"Authorization": f"Bearer {assertion}",
                     "Accept": "application/vnd.github+json"},
            timeout=15,
        )
        r.raise_for_status()
        body = r.json()
        self._cached = body["token"]
        # expires_at is ISO8601 ~1h out; refresh a minute early via a fixed TTL.
        self._cached_exp = now + 3000
        return self._cached


def gh(cfg, auth, method, path, **kw):
    r = requests.request(
        method,
        f"{API}{path}",
        headers={"Authorization": f"Bearer {auth.token()}",
                 "Accept": "application/vnd.github+json",
                 "X-GitHub-Api-Version": "2022-11-28"},
        timeout=20,
        **kw,
    )
    r.raise_for_status()
    return r.json() if r.text else {}


def count_matching_queued_jobs(cfg, auth):
    """Number of queued jobs on the repo whose labels ⊇ our match set."""
    demand = 0
    for status in ("queued", "in_progress"):
        runs = gh(cfg, auth, "GET",
                  f"/repos/{cfg.owner}/{cfg.repo}/actions/runs"
                  f"?status={status}&per_page=50").get("workflow_runs", [])
        for run in runs:
            jobs = gh(cfg, auth, "GET",
                      f"/repos/{cfg.owner}/{cfg.repo}/actions/runs/{run['id']}/jobs"
                      f"?per_page=100").get("jobs", [])
            for job in jobs:
                if job.get("status") == "queued" and \
                   cfg.match_labels.issubset(set(job.get("labels", []))):
                    demand += 1
    return demand


def active_runner_jobs(batch, cfg):
    """Runner Jobs that haven't finished (pending or running a CI job)."""
    jobs = batch.list_namespaced_job(cfg.namespace, label_selector=cfg.label_selector).items
    active = 0
    for j in jobs:
        s = j.status
        if not (s.succeeded or s.failed):
            active += 1
    return active


def make_jit_config(cfg, auth):
    name = f"octans-gpu-{uuid.uuid4().hex[:8]}"
    body = gh(cfg, auth, "POST",
              f"/repos/{cfg.owner}/{cfg.repo}/actions/runners/generate-jitconfig",
              json={"name": name,
                    "runner_group_id": 1,
                    "labels": cfg.runner_labels.split(","),
                    "work_folder": "_work"})
    return name, body["encoded_jit_config"]


def create_runner_job(batch, cfg, auth):
    name, jit = make_jit_config(cfg, auth)
    container = client.V1Container(
        name="runner",
        image=cfg.runner_image,
        env=[client.V1EnvVar(name="JITCONFIG", value=jit)],
        resources=client.V1ResourceRequirements(
            requests={"cpu": cfg.cpu_request, "memory": cfg.mem_request},
            limits={"cpu": cfg.cpu_limit, "memory": cfg.mem_limit,
                    "nvidia.com/gpu": cfg.gpu_count},
        ),
        security_context=client.V1SecurityContext(
            run_as_non_root=True,
            run_as_user=1001,
            allow_privilege_escalation=False,
            capabilities=client.V1Capabilities(drop=["ALL"]),
            seccomp_profile=client.V1SeccompProfile(type="RuntimeDefault"),
        ),
    )
    pod_spec = client.V1PodSpec(
        restart_policy="Never",
        containers=[container],
        image_pull_secrets=[client.V1LocalObjectReference(name=cfg.image_pull_secret)]
        if cfg.image_pull_secret else None,
    )
    job = client.V1Job(
        metadata=client.V1ObjectMeta(name=name, labels={"app": "octans-gpu-runner"}),
        spec=client.V1JobSpec(
            backoff_limit=0,
            ttl_seconds_after_finished=cfg.job_ttl,
            active_deadline_seconds=cfg.job_deadline,
            template=client.V1PodTemplateSpec(
                metadata=client.V1ObjectMeta(labels={"app": "octans-gpu-runner"}),
                spec=pod_spec,
            ),
        ),
    )
    batch.create_namespaced_job(cfg.namespace, job)
    log.info("created ephemeral runner Job %s", name)


def main():
    logging.basicConfig(level=logging.INFO,
                        format="%(asctime)s %(levelname)s %(name)s %(message)s")
    cfg = Settings()
    auth = GitHubAuth()

    if os.environ.get("KUBERNETES_SERVICE_HOST"):
        config.load_incluster_config()
    else:
        config.load_kube_config()
    batch = client.BatchV1Api()

    log.info("dispatcher up: repo=%s/%s ns=%s match=%s max=%d gpu=%s",
             cfg.owner, cfg.repo, cfg.namespace, sorted(cfg.match_labels),
             cfg.max_runners, cfg.gpu_count)

    spawns = []  # rolling timestamps of runner Jobs we've created (circuit breaker)
    tripped = False
    while True:
        try:
            demand = count_matching_queued_jobs(cfg, auth)
            active = active_runner_jobs(batch, cfg)
            desired = min(cfg.max_runners, demand)
            now = time.time()
            spawns[:] = [t for t in spawns if now - t <= cfg.circuit_window]
            if active < desired:
                if len(spawns) >= cfg.circuit_max:
                    if not tripped:
                        log.error("CIRCUIT BREAKER: %d runner spawns in the last %ds but jobs "
                                  "still queued (demand=%d) — runners are failing fast. Refusing "
                                  "to spawn more; check the runner image/version.",
                                  len(spawns), cfg.circuit_window, demand)
                        tripped = True
                else:
                    tripped = False
                    for _ in range(desired - active):
                        create_runner_job(batch, cfg, auth)
                        spawns.append(time.time())
            elif demand or active:
                log.info("steady: demand=%d active=%d (max=%d)", demand, active, cfg.max_runners)
        except requests.HTTPError as e:
            log.error("github api error: %s %s", e, getattr(e.response, "text", ""))
        except Exception as e:  # keep the loop alive; a transient error must not kill the pod
            log.exception("reconcile error: %s", e)
        time.sleep(cfg.poll_interval)


if __name__ == "__main__":
    main()
