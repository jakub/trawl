#!/usr/bin/env python3
"""Resolve a release event to one tag commit, emitting GitHub job outputs.

Run from the workflow checkout. Fetch the exact remote tag rather than trusting
local tags or Git's branch/tag name disambiguation. No release is published.
"""

import re
import subprocess
import sys

from release_version import references


def resolve(event, ref, requested_tag):
    if event == "workflow_dispatch":
        if not ref.startswith("refs/tags/"):
            raise ValueError(
                "workflow_dispatch must run on a v* tag ref (pass --ref <tag>) because "
                "cloudflare-site and cloudflare-apt environments allow only v* tags"
            )
        references(ref.removeprefix("refs/tags/"))
        tag = requested_tag
    elif event == "push" and ref.startswith("refs/tags/"):
        tag = ref.removeprefix("refs/tags/")
    else:
        raise ValueError("release requires a tag push or workflow_dispatch")
    references(tag)  # refuses anything but a v-prefixed SemVer tag

    subprocess.run(
        ["git", "fetch", "--no-tags", "--depth=1", "origin", f"refs/tags/{tag}"],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    commit = subprocess.check_output(
        ["git", "rev-parse", "--verify", "FETCH_HEAD^{commit}"], text=True
    ).strip()
    if re.fullmatch(r"[0-9a-f]{40}", commit) is None:
        raise ValueError("release tag did not resolve to a commit SHA")
    return tag, commit


if __name__ == "__main__":
    try:
        if len(sys.argv) != 4:
            raise ValueError("usage: resolve-source.py EVENT REF REQUESTED_TAG")
        tag, commit = resolve(*sys.argv[1:])
    except (ValueError, subprocess.CalledProcessError) as error:
        print(f"Release source resolution failed: {error}", file=sys.stderr)
        sys.exit(1)
    # Emit nothing until both validation and resolution have succeeded.
    print(f"tag={tag}\nsha={commit}")
