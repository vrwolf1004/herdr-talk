"""Puts the linked herdr-dock-grid src folder on sys.path, so its dock_layout and herdr_api are the ones used.

Import this before herdr_api. herdr_api cannot be used to find the grid, so the plugin list is read here.
"""

import os
import re
import subprocess
import tempfile
import sys


def _grid_src():
    herdr = os.environ.get("HERDR_BIN_PATH") or "herdr"
    try:
        with tempfile.TemporaryFile() as out:  # 파이프를 쓰면 자식 프로세스가 잡고 있어 제한 시간이 안 지켜진다
            subprocess.run([herdr, "plugin", "list"], stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.DEVNULL, timeout=10)
            out.seek(0)
            listing = out.read().decode("utf-8", errors="replace")
    except (OSError, subprocess.TimeoutExpired):
        return None
    for line in listing.splitlines():
        match = re.match(r"^- herdr-dock-grid \(.*\) enabled \[local:(.+)\]$", line.strip())
        if match:
            return os.path.join(match.group(1), "src")
    return None


grid_src = _grid_src()
if grid_src is None:
    sys.exit("herdr-dock-grid 가 링크되어 있지 않습니다. 먼저 herdr plugin link <herdr-dock-grid 경로> 를 실행하세요.")
# herdr-dock-grid keeps dock_layout in dockgrid_core/ and herdr_api in dockgrid_extend/. The flat names need those
# folders on the path, and dock_layout's `from dockgrid_extend import herdr_api` needs src itself.
for folder in (grid_src, os.path.join(grid_src, "dockgrid_core"), os.path.join(grid_src, "dockgrid_extend")):
    if os.path.isdir(folder):
        sys.path.insert(0, folder)