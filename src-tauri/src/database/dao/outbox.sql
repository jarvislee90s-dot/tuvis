CREATE TABLE IF NOT EXISTS agy_lanes(
 host TEXT NOT NULL, scope TEXT NOT NULL, revision INTEGER NOT NULL DEFAULT 0,
 paused INTEGER NOT NULL DEFAULT 0, waiting_device TEXT, waiting_action TEXT, waiting_turn TEXT,
 PRIMARY KEY(host,scope)
);
CREATE TABLE IF NOT EXISTS agy_outbox(
 seq INTEGER PRIMARY KEY AUTOINCREMENT, host TEXT NOT NULL, scope TEXT NOT NULL,
 device TEXT NOT NULL, action TEXT NOT NULL, view_stamp TEXT NOT NULL, payload TEXT NOT NULL,
 UNIQUE(device,host,action),
 FOREIGN KEY(device,host,action) REFERENCES agy_actions(device,host,action)
);
CREATE INDEX IF NOT EXISTS agy_fifo ON agy_outbox(host,scope,seq);
CREATE TABLE IF NOT EXISTS agy_queue_edits(
 device TEXT NOT NULL, host TEXT NOT NULL, action TEXT NOT NULL, result TEXT NOT NULL,
 PRIMARY KEY(device,host,action),
 FOREIGN KEY(device,host,action) REFERENCES agy_actions(device,host,action)
);
-- 仅有确定未发的原动作可释放等待。accepted/applied 仍须等正式新回合。
CREATE TRIGGER IF NOT EXISTS agy_unblock_unsent AFTER UPDATE OF phase ON agy_actions
WHEN NEW.phase='notSent' AND NEW.kind='send'
BEGIN
 UPDATE agy_lanes SET waiting_device=NULL,waiting_action=NULL,revision=revision+1
 WHERE host=NEW.host AND scope=NEW.scope AND waiting_device=NEW.device AND waiting_action=NEW.action;
END;
CREATE TABLE IF NOT EXISTS agy_relay(
 host TEXT NOT NULL,scope TEXT NOT NULL,reason TEXT,resume_seq INTEGER,resume_turn TEXT,
 PRIMARY KEY(host,scope)
);
CREATE TABLE IF NOT EXISTS agy_consumed(
 host TEXT NOT NULL,scope TEXT NOT NULL,turn TEXT NOT NULL,
 PRIMARY KEY(host,scope,turn)
);
CREATE TABLE IF NOT EXISTS agy_reauthorized(
 seq INTEGER PRIMARY KEY REFERENCES agy_outbox(seq) ON DELETE CASCADE,view TEXT NOT NULL
);
CREATE TRIGGER IF NOT EXISTS agy_finish_draft AFTER UPDATE OF phase ON agy_actions
WHEN NEW.phase IN ('accepted','applied') AND NEW.kind='send'
 AND EXISTS(SELECT 1 FROM agy_outbox WHERE device=NEW.device AND host=NEW.host AND action=NEW.action)
BEGIN
 DELETE FROM agy_outbox WHERE device=NEW.device AND host=NEW.host AND action=NEW.action;
 UPDATE agy_lanes SET revision=revision+1 WHERE host=NEW.host AND scope=NEW.scope;
END;
CREATE TRIGGER IF NOT EXISTS agy_hold_draft AFTER UPDATE OF phase ON agy_actions
WHEN NEW.phase='notSent' AND NEW.kind='send'
 AND EXISTS(SELECT 1 FROM agy_outbox WHERE device=NEW.device AND host=NEW.host AND action=NEW.action)
BEGIN
 INSERT INTO agy_relay(host,scope,reason) VALUES(NEW.host,NEW.scope,'notSent')
 ON CONFLICT(host,scope) DO UPDATE SET reason='notSent',resume_seq=NULL;
END;
-- 从 A 的正式结束交接给另一设备/窗口的 B 时保留原动作键，直到 B 完成认领。
CREATE TABLE IF NOT EXISTS agy_predecessor(
 host TEXT NOT NULL,scope TEXT NOT NULL,device TEXT NOT NULL,action TEXT NOT NULL,
 PRIMARY KEY(host,scope),
 FOREIGN KEY(device,host,action) REFERENCES agy_actions(device,host,action)
);
-- 队首阻断可能比原件存活更久。只保留阻断来源的动作键与持久视图摘要，不保存票据。
CREATE TABLE IF NOT EXISTS agy_hold_owner(
 host TEXT NOT NULL, scope TEXT NOT NULL, device TEXT NOT NULL, action TEXT NOT NULL,
 view_stamp TEXT NOT NULL, PRIMARY KEY(host,scope),
 FOREIGN KEY(host,scope) REFERENCES agy_relay(host,scope) ON DELETE CASCADE,
 FOREIGN KEY(device,host,action) REFERENCES agy_actions(device,host,action) ON DELETE CASCADE
);
CREATE TRIGGER IF NOT EXISTS agy_forget_hold_owner AFTER UPDATE OF reason ON agy_relay
WHEN OLD.reason IS NOT NEW.reason
BEGIN
 DELETE FROM agy_hold_owner WHERE host=NEW.host AND scope=NEW.scope;
END;
-- 解除阻断后，仅允许本回合、本主体自然接续。显式恢复进一步绑定单条。
CREATE TABLE IF NOT EXISTS agy_continuation(
 host TEXT NOT NULL, scope TEXT NOT NULL, turn TEXT, device TEXT NOT NULL,
 pairing INTEGER NOT NULL, view_stamp TEXT NOT NULL, session TEXT NOT NULL, only_seq INTEGER,
 PRIMARY KEY(host,scope),
 FOREIGN KEY(host,scope) REFERENCES agy_lanes(host,scope) ON DELETE CASCADE
);

-- 直发已确证未提交才允许原设备显式重试。队列副本仅经取回操作在同一事务内释放。
CREATE TRIGGER IF NOT EXISTS agy_release_direct_upload AFTER UPDATE OF phase ON agy_actions
WHEN NEW.phase='notSent' AND OLD.phase IN ('reserved','dispatching') AND NEW.kind='send'
 AND NOT EXISTS(SELECT 1 FROM agy_outbox WHERE device=NEW.device AND host=NEW.host AND action=NEW.action)
BEGIN
 UPDATE agy_uploads SET state='ready',owner_action=NULL
 WHERE device=NEW.device AND host=NEW.host AND scope=NEW.scope AND owner_action=NEW.action AND state='owned';
END;

-- 停止覆盖的范围由本地单调 seq 界定，撤回和取回不能把用户的授权转给下一项。
CREATE TABLE IF NOT EXISTS agy_stopped_queue(
 host TEXT NOT NULL, scope TEXT NOT NULL, through_seq INTEGER NOT NULL,
 granted_seq INTEGER, granted_turn TEXT, granted_device TEXT, granted_action TEXT,
 PRIMARY KEY(host,scope)
);
-- 已确认首项正式送达后由原 waiting_action 接棒，仍须经过 T17 自然结束核验。
CREATE TRIGGER IF NOT EXISTS agy_stopped_queue_applied AFTER UPDATE OF phase ON agy_actions
WHEN NEW.kind='send' AND NEW.phase='applied'
BEGIN
 DELETE FROM agy_stopped_queue WHERE host=NEW.host AND scope=NEW.scope
 AND granted_device=NEW.device AND granted_action=NEW.action
 AND EXISTS(SELECT 1 FROM agy_lanes WHERE host=NEW.host AND scope=NEW.scope
 AND waiting_device=NEW.device AND waiting_action=NEW.action);
END;
