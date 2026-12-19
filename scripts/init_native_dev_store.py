"""专用 Codex Native Dev 库初始化：只复制结构、只登记一台批准设备。

安全边界：
* 源库以只读方式打开（`mode=ro`），不写日用库；
* 只取 `sqlite_master` 的 DDL 在空库重放——**不复制任何业务数据**；
* 目标库已存在则拒绝（绝不覆盖既有专用配对库）。

用法：python -I init_native_dev_store.py <daily_db> <target_db> <device_id>
"""

import os
import sqlite3
import sys
import time

DAILY, TARGET, DEVICE = sys.argv[1], sys.argv[2], sys.argv[3]

if os.path.exists(TARGET):
    print("TARGET_EXISTS")
    sys.exit(2)

src = sqlite3.connect("file:" + DAILY + "?mode=ro", uri=True)
ddl = [
    row[0]
    for row in src.execute(
        "SELECT sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'"
    )
]
src.close()

os.makedirs(os.path.dirname(TARGET), exist_ok=True)
dst = sqlite3.connect(TARGET)
for stmt in ddl:
    dst.execute(stmt)

now = int(time.time() * 1000)
dst.execute(
    "INSERT OR REPLACE INTO remote_devices"
    "(id,name,ua,origin_ip,fingerprint,via,first_paired_at,last_seen_at,revoked)"
    " VALUES(?,?,?,?,?,?,?,?,0)",
    (DEVICE, "codex-native-dev", "codex-native-dev", "local", "", "lan", now, now),
)
dst.commit()
dst.close()
print("STORE_INIT_OK tables=%d" % len(ddl))
