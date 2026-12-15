#!/usr/bin/env python3
"""T5 只读预检：确认批准线程 A 的 source/rollout/originator 均在白名单内。

用法：python check-native-queue-thread.py <thread-uuid>
只打印 source、originator、ID 是否匹配、rollout 是否可读；不打印线程 ID、路径或正文。
退出码：0 通过；2 线程不存在；3 source 拒绝；4 rollout 缺失；5 rollout 不可读；
6 originator 拒绝。
"""
import json
import os
import sqlite3
import sys


def find_key(obj, key):
    if isinstance(obj, dict):
        if key in obj:
            return obj[key]
        for value in obj.values():
            found = find_key(value, key)
            if found is not None:
                return found
    elif isinstance(obj, list):
        for value in obj:
            found = find_key(value, key)
            if found is not None:
                return found
    return None


def main() -> int:
    if len(sys.argv) != 2:
        print("USAGE: check-native-queue-thread.py <thread-uuid>")
        return 64
    thread_id = sys.argv[1]
    state = os.path.expanduser("~/.codex/state_5.sqlite")
    con = sqlite3.connect("file:" + state + "?mode=ro", uri=True)
    row = con.execute(
        "select source, archived, rollout_path from threads where id=?", (thread_id,)
    ).fetchone()
    if not row:
        print("THREAD_MISSING")
        return 2
    source, archived, rollout = row
    print("SOURCE=" + str(source))
    print("ARCHIVED=" + str(archived))
    if source not in ("app", "vscode"):
        print("SOURCE_REJECTED")
        return 3
    if archived != 0:
        print("ARCHIVED_REJECTED")
        return 7
    if not rollout or not os.path.isfile(rollout):
        print("ROLLOUT_MISSING")
        return 4
    try:
        with open(rollout, "r", encoding="utf-8", errors="replace") as handle:
            obj = json.loads(handle.readline())
    except Exception:
        print("ROLLOUT_UNREADABLE")
        return 5
    if not isinstance(obj, dict) or obj.get("type") != "session_meta":
        print("SESSION_META_MISSING")
        return 8
    payload = obj.get("payload")
    if not isinstance(payload, dict):
        print("SESSION_META_PAYLOAD_MISSING")
        return 8
    origin = payload.get("originator")
    meta_id = payload.get("id")
    meta_source = payload.get("source")
    id_match = meta_id == thread_id
    print("ORIGINATOR=" + str(origin))
    print("META_SOURCE=" + str(meta_source))
    print("ID_MATCH=" + str(id_match))
    if not id_match:
        print("ID_MISMATCH")
        return 9
    if meta_source is not None and meta_source not in ("app", "vscode"):
        print("META_SOURCE_REJECTED")
        return 10
    if origin not in ("Codex Desktop", "codex_work_desktop"):
        print("ORIGINATOR_REJECTED")
        return 6
    print("PREFLIGHT_OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
