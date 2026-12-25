"""Ovelo 外掛範例：CPU 與記憶體使用率。

設定檔（%APPDATA%\\Ovelo\\config.toml）：

    [module.widget-sysinfo]
    title = "系統"
    icon = "\\uE7F4"
    command = "pythonw D:\\Ovelo\\scripts\\plugins\\sysinfo.py"

再把 "widget-sysinfo" 拖進設定視窗的某個模式。

示範「只在看得到時才工作」：Ovelo 展開面板時寫入 {"event":"shown"}，收合時寫入 {"event":"hidden"}；
收合期間這個外掛完全不量、不印，等於 0 CPU。點一下區塊會切換顯示 CPU／記憶體。
只用 Python 標準函式庫（ctypes 呼叫 Windows API），不需要另外安裝套件。
"""

import ctypes
import json
import os
import sys
import threading
from ctypes import wintypes

k32 = ctypes.windll.kernel32

# Python 輸出到 pipe 時預設用系統的編碼（繁體中文 Windows 是 Big5），遇到 Big5 沒有的字會出錯結束，所以改用 UTF-8
sys.stdout.reconfigure(encoding="utf-8")


class MEMORYSTATUSEX(ctypes.Structure):
    _fields_ = [
        ("dwLength", wintypes.DWORD),
        ("dwMemoryLoad", wintypes.DWORD),
        ("ullTotalPhys", ctypes.c_ulonglong),
        ("ullAvailPhys", ctypes.c_ulonglong),
        ("ullTotalPageFile", ctypes.c_ulonglong),
        ("ullAvailPageFile", ctypes.c_ulonglong),
        ("ullTotalVirtual", ctypes.c_ulonglong),
        ("ullAvailVirtual", ctypes.c_ulonglong),
        ("ullAvailExtendedVirtual", ctypes.c_ulonglong),
    ]


def system_times():
    idle, kernel, user = wintypes.FILETIME(), wintypes.FILETIME(), wintypes.FILETIME()
    k32.GetSystemTimes(ctypes.byref(idle), ctypes.byref(kernel), ctypes.byref(user))
    v = lambda f: (f.dwHighDateTime << 32) | f.dwLowDateTime  # noqa: E731
    return v(idle), v(kernel) + v(user)


def memory():
    m = MEMORYSTATUSEX()
    m.dwLength = ctypes.sizeof(m)
    k32.GlobalMemoryStatusEx(ctypes.byref(m))
    used = (m.ullTotalPhys - m.ullAvailPhys) / 2**30
    return m.dwMemoryLoad, used, m.ullTotalPhys / 2**30


def emit(**fields):
    sys.stdout.write(json.dumps(fields, ensure_ascii=False) + "\n")
    sys.stdout.flush()


visible = threading.Event()
show_memory = False


def read_events():
    global show_memory
    for line in sys.stdin:
        try:
            e = json.loads(line).get("event")
        except ValueError:
            continue
        if e == "shown":
            visible.set()
        elif e == "hidden":
            visible.clear()
        elif e == "click":
            show_memory = not show_memory
    # Ovelo 結束了（標準輸入關閉）：外掛也結束。在執行緒裡 sys.exit 只會結束這條執行緒
    os._exit(0)


threading.Thread(target=read_events, daemon=True).start()
emit(title="系統", text="—", sub="展開面板時更新")

last = system_times()
while True:
    visible.wait()  # 收合時停在這裡，不耗 CPU
    stop = threading.Event()
    stop.wait(1.0)
    if not visible.is_set():
        continue
    now = system_times()
    idle, total = now[0] - last[0], now[1] - last[1]
    last = now
    cpu = 0 if total <= 0 else max(0.0, min(1.0, 1 - idle / total))
    load, used, total_gb = memory()
    if show_memory:
        emit(title="記憶體", text=f"{load}%", sub=f"{used:.1f} / {total_gb:.0f} GB・點一下看 CPU", value=load / 100, danger=load >= 90)
    else:
        emit(title="CPU", text=f"{cpu * 100:.0f}%", sub="點一下看記憶體", value=cpu, danger=cpu >= 0.9)
