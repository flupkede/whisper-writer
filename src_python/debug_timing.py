import os
import time

_ENABLED = os.environ.get('WW_DEBUG_TIMING') == '1'
_prev = [None]


def t(label):
    """Phase timing probe; active only when WW_DEBUG_TIMING=1."""
    if not _ENABLED:
        return
    now = time.perf_counter()
    prev = _prev[0]
    _prev[0] = now
    delta = 0.0 if prev is None else (now - prev) * 1000.0
    print(f'[TIMING] t={now:.3f} +{delta:8.1f}ms  {label}', flush=True)
