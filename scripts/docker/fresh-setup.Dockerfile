ARG BASE_IMAGE=rust:1.94.1-bookworm
FROM ${BASE_IMAGE}

# Dedicated unprivileged user with no pre-existing WillDeep config or provider keys.
RUN useradd -m -u 10001 -s /bin/bash freshuser \
    && mkdir -p /opt/willdeep-verify /home/freshuser/workspace \
    && chown -R freshuser:freshuser /opt/willdeep-verify /home/freshuser

COPY willdeep /opt/willdeep-bin/willdeep
COPY verify_fresh_setup_inside.py /opt/willdeep-verify/verify_fresh_setup_inside.py
RUN chmod 0755 /opt/willdeep-verify/verify_fresh_setup_inside.py

USER freshuser
WORKDIR /home/freshuser/workspace

# Ensure no cloud provider keys leak into the clean container environment.
ENV WILLDEEP_TELEMETRY_DISABLED=1 \
    WILLDEEP_LOCAL_DISCOVERY=0 \
    NO_PROXY=127.0.0.1,localhost

ENTRYPOINT ["python3", "/opt/willdeep-verify/verify_fresh_setup_inside.py"]
