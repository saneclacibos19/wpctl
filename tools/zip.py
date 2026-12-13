#!/usr/bin/env python3
"""Pack a module directory into a deterministic ZIP with Unix modes."""
import os, sys, zipfile

def mode_for(path):
    name = os.path.basename(path)
    if os.path.isdir(path):
        return 0o755
    if name.endswith('.sh') or name == 'wpctl':
        return 0o755
    return 0o644

def main(src, dst):
    src = os.path.abspath(src)
    files = []
    for root, dirs, names in os.walk(src):
        dirs.sort()
        for n in sorted(names):
            full = os.path.join(root, n)
            rel = os.path.relpath(full, src)
            files.append((rel, full))
    with zipfile.ZipFile(dst, 'w', zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for rel, full in files:
            st = os.stat(full)
            info = zipfile.ZipInfo(rel.replace(os.sep, '/'), date_time=(2024, 1, 1, 0, 0, 0))
            info.external_attr = (mode_for(full) & 0xFFFF) << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            with open(full, 'rb') as f:
                z.writestr(info, f.read())
    print(f"{dst}: {len(files)} files, {os.path.getsize(dst)} bytes")

if __name__ == '__main__':
    main(sys.argv[1], sys.argv[2])
