#!/usr/bin/env python3
"""CLI entry point: python3 tools/npu-aot/npu_aot.py <command> ..."""
from __future__ import annotations

import os
import sys

_HERE = os.path.dirname(os.path.abspath(__file__))
if _HERE not in sys.path:
    sys.path.insert(0, _HERE)

from npu_aot.cli import main

if __name__ == "__main__":
    raise SystemExit(main())
