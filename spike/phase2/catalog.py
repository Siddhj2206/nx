#!/usr/bin/env python3
"""nx 2.0 Phase 2 spike: turn nix-eval-jobs output into the tools catalog.

Reads jobs.jsonl, keeps free x86_64-linux attributes that evaluated, asks
cache.nixos.org which of their outputsToInstall it has (narinfo), and reads
each present path's file listing (.ls) for bin/ entries. Writes
catalog.json(.zst) and prints the numbers the plan needs.
"""
import concurrent.futures as cf, json, lzma, sys, time, urllib.request, urllib.error, brotli, zstandard

CACHE = "https://cache.nixos.org"
jobs_path, out = sys.argv[1], sys.argv[2]

t0 = time.time()
entries, errors = {}, 0
for line in open(jobs_path):
    j = json.loads(line)
    if "error" in j:
        errors += 1
        continue
    if j.get("system") != "x86_64-linux":
        continue
    meta = j.get("meta") or {}
    outs = j.get("outputs") or {}
    want = meta.get("outputsToInstall") or (["out"] if "out" in outs else list(outs)[:1])
    paths = [outs[o] for o in want if outs.get(o)]
    if not paths:
        continue
    entries[j["attr"]] = {
        "name": j.get("name"),
        "version": meta.get("version") or "",
        "description": (meta.get("description") or "")[:200],
        "mainProgram": meta.get("mainProgram"),
        "paths": paths,
    }
print(f"jobs: {len(entries)} attributes with outputs, {errors} eval errors ({time.time()-t0:.0f}s)")

paths = sorted({p for e in entries.values() for p in e["paths"]})
print(f"distinct output paths: {len(paths)}")

def get(url):
    for attempt in range(4):
        try:
            with urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": "nx-catalog-spike"}), timeout=30) as r:
                return r.status, r.read(), r.headers.get("Content-Encoding")
        except urllib.error.HTTPError as e:
            if e.code in (403, 404):
                return e.code, b"", None
        except Exception:
            pass
        time.sleep(0.5 * 2 ** attempt)
    return 0, b"", None

def probe(p):
    h = p.split("/")[3][:32]
    st, _, _ = get(f"{CACHE}/{h}.narinfo")
    if st != 200:
        return p, st, None
    st, body, enc = get(f"{CACHE}/{h}.ls")
    if st != 200:
        return p, 200, None
    try:
        data = {"br": brotli.decompress, "zstd": lambda b: zstandard.ZstdDecompressor().decompressobj().decompress(b),
                "xz": lzma.decompress}.get(enc, lambda b: b)(body)
        root = json.loads(data)["root"]
    except Exception:
        return p, 200, None
    bins = []
    b = (root.get("entries") or {}).get("bin")
    if b and b.get("type") == "directory":
        bins = sorted(n for n, e in (b.get("entries") or {}).items()
                      if e.get("type") in ("regular", "symlink") and not n.startswith("."))
    return p, 200, bins

t1 = time.time()
present, bins, no_ls = {}, {}, 0
with cf.ThreadPoolExecutor(128) as ex:
    for i, (p, st, b) in enumerate(ex.map(probe, paths)):
        present[p] = st == 200
        if st == 200 and b is None:
            no_ls += 1
        bins[p] = b or []
        if i % 20000 == 0:
            print(f"  probed {i} ({time.time()-t1:.0f}s)", flush=True)
print(f"cache has {sum(present.values())}/{len(paths)} paths; {no_ls} without a listing; probed in {time.time()-t1:.0f}s")

catalog = {}
for attr, e in entries.items():
    if not all(present.get(p) for p in e["paths"]):
        continue
    e["bin"] = sorted({b for p in e["paths"] for b in bins.get(p, [])})
    catalog[attr] = e
with_bin = sum(1 for e in catalog.values() if e["bin"])
print(f"catalog: {len(catalog)} installable attributes, {with_bin} with binaries, "
      f"{sum(1 for e in catalog.values() if e['mainProgram'])} with mainProgram")
index = {}
for attr, e in catalog.items():
    for b in e["bin"]:
        index.setdefault(b, []).append(attr)
print(f"binary names: {len(index)}; names in more than one attribute: {sum(1 for v in index.values() if len(v) > 1)}")
for name in ["rg", "nvim", "git", "python3", "node", "gh", "kubectl", "fd", "jq", "cargo"]:
    print(f"  {name}: {sorted(index.get(name, []), key=len)[:5]}")
json.dump(catalog, open(out, "w"), separators=(",", ":"), sort_keys=True)
