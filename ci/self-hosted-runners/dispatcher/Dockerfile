# The dispatcher is tiny and never touches the GPU.
#   docker build -t ghcr.io/ilithebutterfly/octans-runner-dispatcher:latest ci/self-hosted-runners/dispatcher
#   docker push  ghcr.io/ilithebutterfly/octans-runner-dispatcher:latest
FROM python:3.12-slim

WORKDIR /app
COPY requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt
COPY dispatcher.py .

# Non-root, restricted-PodSecurity friendly.
RUN useradd -u 1001 -m app
USER 1001
ENTRYPOINT ["python", "-u", "dispatcher.py"]
