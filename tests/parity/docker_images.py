#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Resolve Docker Official Images for the reference tools by manifest digest."""

import re
import subprocess
import sys


ECR_LIBRARY = "public.ecr.aws/docker/library/"


def official_image(docker, reference, *, platform=None, offline=False):
    """Use either cached reference before pulling the same manifest from a registry."""
    image = reference.removeprefix(ECR_LIBRARY)
    if not re.fullmatch(r"[a-z0-9]+(?:[._-][a-z0-9]+)*@sha256:[0-9a-f]{64}", image):
        raise ValueError(f"Expected a Docker Official Image pinned by SHA-256 digest: {reference}")
    images = (ECR_LIBRARY + image, "docker.io/library/" + image)
    target = ["--platform", platform] if platform else []
    for image in images:
        cached = subprocess.run([docker, "image", "inspect", *target, image], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if cached.returncode == 0:
            return image

    if offline:
        raise RuntimeError(f"Missing cached image for {platform}: {reference}")

    pull = subprocess.run([docker, "pull", *target, images[0]], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    if pull.stderr:
        print(pull.stderr, end="", file=sys.stderr)
    if pull.returncode == 0:
        return images[0]
    if not re.search(r"\b429\b|too\s*many\s*requests", pull.stderr, re.IGNORECASE):
        pull.check_returncode()
    print(f"Image pull rate limited. Fetching {images[1]} from Docker Hub.", file=sys.stderr)
    subprocess.run([docker, "pull", *target, images[1]], stdout=subprocess.DEVNULL, check=True)
    return images[1]
