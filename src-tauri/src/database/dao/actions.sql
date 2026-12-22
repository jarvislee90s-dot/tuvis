CREATE TABLE IF NOT EXISTS agy_actions(
 device TEXT NOT NULL, host TEXT NOT NULL, action TEXT NOT NULL,
 session TEXT NOT NULL, scope TEXT NOT NULL, kind TEXT NOT NULL,
 fingerprint TEXT NOT NULL, phase TEXT NOT NULL, created_ms INTEGER NOT NULL,
 native_ref TEXT, reason TEXT, device_name TEXT NOT NULL DEFAULT '',
 view TEXT NOT NULL DEFAULT '', PRIMARY KEY(device,host,action)
);
CREATE UNIQUE INDEX IF NOT EXISTS agy_active_send
 ON agy_actions(host,scope) WHERE kind='send'
 AND phase IN ('reserved','dispatching','accepted','unknown');
CREATE TABLE IF NOT EXISTS agy_http_actions(
 device TEXT NOT NULL, host TEXT NOT NULL, action TEXT NOT NULL,
 request_digest TEXT NOT NULL, token_digest TEXT NOT NULL, pairing INTEGER NOT NULL,
 PRIMARY KEY(device,host,action),
 FOREIGN KEY(device,host,action) REFERENCES agy_actions(device,host,action) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS agy_decision_locks(
 host TEXT NOT NULL, scope TEXT NOT NULL, object_key TEXT NOT NULL,
 device TEXT NOT NULL, action TEXT NOT NULL, kind TEXT NOT NULL, phase TEXT NOT NULL,
 PRIMARY KEY(host,scope,object_key)
);
-- 只记录首次停止消费时的等待关系，迟到回执不得清除新回合等待。
CREATE TABLE IF NOT EXISTS agy_stop_wait(
 device TEXT NOT NULL, host TEXT NOT NULL, action TEXT NOT NULL,
 scope TEXT NOT NULL, waiting_device TEXT, waiting_action TEXT, waiting_turn TEXT,
 PRIMARY KEY(device,host,action),
 FOREIGN KEY(device,host,action) REFERENCES agy_actions(device,host,action) ON DELETE CASCADE
);
-- 只存原待发键及分段进展，不复制原文。停止核实后仅原调用栈有资格进入下一阶段。
CREATE TABLE IF NOT EXISTS agy_steer(
 device TEXT NOT NULL, host TEXT NOT NULL, action TEXT NOT NULL,
 source_action TEXT NOT NULL, seq INTEGER NOT NULL, path TEXT NOT NULL,
 stage TEXT NOT NULL, revision INTEGER NOT NULL,
 PRIMARY KEY(device,host,action),
 FOREIGN KEY(device,host,action) REFERENCES agy_actions(device,host,action) ON DELETE CASCADE
);
-- 引导不会停止回合。复用队首恢复资格时保留独立提示，避免错误宣称已中断。
CREATE TABLE IF NOT EXISTS agy_guided_queue(
 host TEXT NOT NULL, scope TEXT NOT NULL, PRIMARY KEY(host,scope)
);
-- 同根所有窗口共享。停止或引导正式结算后，旧视图不能借新一代资格发起动作。
CREATE TABLE IF NOT EXISTS agy_turn_epoch(
 host TEXT NOT NULL, scope TEXT NOT NULL, generation INTEGER NOT NULL,
 PRIMARY KEY(host,scope)
);
