#!/usr/bin/env python3
"""Turn nix-eval-jobs JSON lines into the kuiper catalog for x86_64-linux."""

import concurrent.futures
import json
import lzma
import sys
import time
import urllib.error
import urllib.request

import brotli
import zstandard

CACHE = "https://cache.nixos.org"


def get(path):
    request = urllib.request.Request(f"{CACHE}/{path}", headers={"User-Agent": "kuiper-catalog"})
    for attempt in range(4):
        try:
            with urllib.request.urlopen(request, timeout=30) as response:
                return response.read(), response.headers.get("Content-Encoding")
        except urllib.error.HTTPError as error:
            if error.code in (403, 404):
                return None, None
            if attempt == 3:
                raise
        except (OSError, TimeoutError):
            if attempt == 3:
                raise
        time.sleep(0.5 * 2**attempt)


def probe(job):
    path, list_bins = job
    hash_part = path.removeprefix("/nix/store/")[:32]
    narinfo, _ = get(f"{hash_part}.narinfo")
    if narinfo is None:
        return path, None
    if not list_bins:
        return path, []
    listing, encoding = get(f"{hash_part}.ls")
    if listing is None:
        return path, []
    try:
        if encoding == "br":
            listing = brotli.decompress(listing)
        elif encoding == "xz":
            listing = lzma.decompress(listing)
        elif encoding == "zstd":
            listing = zstandard.ZstdDecompressor().decompressobj().decompress(listing)
        root = json.loads(listing)["root"]
        binary_dir = root.get("entries", {}).get("bin", {})
        bins = [
            name for name, entry in binary_dir.get("entries", {}).items()
            if entry.get("type") in ("regular", "symlink") and not name.startswith(".")
        ]
        return path, bins
    except (ValueError, KeyError, lzma.LZMAError, brotli.error, zstandard.ZstdError):
        return path, []


def build(jobs):
    entries = {}
    runtime_paths, dev_paths = set(), set()
    for line in jobs:
        job = json.loads(line)
        if "error" in job or job.get("system") != "x86_64-linux":
            continue
        meta = job.get("meta") or {}
        outputs = job.get("outputs") or {}
        selected = meta.get("outputsToInstall") or (["out"] if "out" in outputs else list(outputs)[:1])
        paths = []
        for name in [*selected, "lib"]:
            path = outputs.get(name)
            if name != "dev" and path and path not in paths:
                paths.append(path)
        paths = paths or [path for name, path in outputs.items() if name != "dev" and path][:1]
        if not paths:
            continue
        dev = outputs.get("dev")
        entries[job["attr"]] = {
            "version": meta.get("version") or job.get("name", "").rsplit("-", 1)[-1],
            "description": (meta.get("description") or "")[:200],
            "mainProgram": meta.get("mainProgram"),
            "paths": paths,
            "dev": dev,
        }
        runtime_paths.update(paths)
        if dev:
            dev_paths.add(dev)

    paths = sorted(runtime_paths | dev_paths)
    print(f"Probing {len(paths)} outputs for {len(entries)} attributes", flush=True)
    available = {}
    with concurrent.futures.ThreadPoolExecutor(max_workers=32) as executor:
        for i, (path, binaries) in enumerate(executor.map(probe, ((p, p in runtime_paths) for p in paths)), 1):
            if binaries is not None:
                available[path] = binaries
            if i % 10000 == 0:
                print(f"Probed {i}/{len(paths)} outputs", flush=True)

    catalog = {}
    for attr, entry in entries.items():
        if not all(path in available for path in entry["paths"]):
            continue
        if entry["dev"] not in available:
            del entry["dev"]
        entry["bin"] = sorted({name for path in entry["paths"] for name in available[path]})
        catalog[attr] = entry
    if not catalog:
        raise SystemExit("The binary cache yielded no installable attributes")
    return catalog


def main(jobs_path, output_path):
    with open(jobs_path, encoding="utf-8") as jobs:
        catalog = build(jobs)
    with open(output_path, "w", encoding="utf-8") as output:
        json.dump(catalog, output, separators=(",", ":"), sort_keys=True)
    print(f"Published catalog data for {len(catalog)} installable attributes")


if __name__ == "__main__":
    main(*sys.argv[1:])
