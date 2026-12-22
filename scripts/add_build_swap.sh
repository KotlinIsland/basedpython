#!/usr/bin/env bash
# give a github-hosted linux runner enough swap to link the release `by`
#
# `by` holds both tools, and fat link-time optimization loads all of it at once, which is more
# than the 16 GiB of a hosted runner: the kernel kills rustc with SIGKILL. a build in a container
# uses the host's swap too

set -euo pipefail

swap=/basedpython-build.swap

sudo fallocate -l 20G "$swap"
sudo chmod 600 "$swap"
sudo mkswap "$swap"
sudo swapon "$swap"

free -h
df -h /

# stop here rather than run out of disk half an hour into the build
available=$(df --output=avail -B1G / | tail -1)
if [ "$available" -lt 12 ]; then
  echo "::error::only ${available} GiB of disk is left for the build" >&2
  exit 1
fi
