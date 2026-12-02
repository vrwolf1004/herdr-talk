"""Puts the linked herdr-dock-grid src folder on sys.path, so its dock_layout and herdr_api are the ones used.

Import this before herdr_api. herdr_api cannot be used to find the grid, so the plugin list is read here.
"""

import os
import re
import subprocess
import sys


def _grid_src():
    herdr = os.environ.get("HERDR_BIN_PATH") or "herdr"
    try:
        listing = subprocess.run([herdr, "plugin", "list"], stdin=subprocess.DEVNULL, capture_output=True, text=True, encoding="utf-8", errors="replace").stdout
    except OSError:
        return None
    for line in listing.splitlines():
        match = re.match(r"^- herdr-dock-grid \(.*\) enabled \[local:(.+)\]$", line.strip())
        if match:
            return os.path.join(match.group(1), "src")
    return None


grid_src = _grid_src()
if grid_src is None:
    sys.exit("herdr-dock-grid 가 링크되어 있지 않습니다. 먼저 herdr plugin link <herdr-dock-grid 경로> 를 실행하세요.")
sys.path.insert(0, grid_src)