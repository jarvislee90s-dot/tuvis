//! 部署归属判定与持久化记录（R07）。
//!
//! 一条 `antigravity_deployments` 记录 = 某个 scope 目标目录下由兔维斯上次成功
//! 部署的摘要；仅当目标路径、类型与实体身份核实且无链接时才比较摘要。外部预置
//! 同名即使与源同内容也不自动接管；已有记录但磁盘缺失只报告缺失，不重建。

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ownership {
    /// 无部署记录、目标也不存在
    Vacant,
    /// 无部署记录、但目标已被外部占用 → 冲突，保留不覆盖
    Conflict,
    /// 有记录、目标摘要与上次部署一致 → 受管拥有
    Owned,
    /// 有记录、目标缺失 → 缺失（不自动重建）
    Missing,
}

/// 归属分类纯核（与任务书断言逐字一致）。
pub fn classify(recorded: Option<&str>, actual: Option<&str>) -> Ownership {
    match (recorded, actual) {
        (None, None) => Ownership::Vacant,
        (None, Some(_)) => Ownership::Conflict,
        (Some(a), Some(b)) if a == b => Ownership::Owned,
        (Some(_), Some(_)) => Ownership::Conflict,
        (Some(_), None) => Ownership::Missing,
    }
}

/// 目标路径实体校验：路径本身及每级父路径不得是链接；返回 false 表示链接/类型异常，
/// 调用方必须按冲突处理，不要跟随链接当受管目标。
pub fn target_is_plain_dir(target: &Path) -> bool {
    if target.is_symlink() {
        return false;
    }
    let mut cur = Some(target);
    while let Some(p) = cur {
        if p.is_symlink() {
            return false;
        }
        cur = p.parent();
    }
    target.is_dir()
}

/// 读取实际目标摘要（仅普通目录才返回；缺失 → None；链接/非目录 → 冲突态由调用方判断）。
pub fn actual_digest(target: &Path) -> Option<String> {
    if !target.exists() || !target.is_dir() || target.is_symlink() {
        return None;
    }
    super::package::digest_package(target).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_ownership_classify_matches_contract() {
        assert_eq!(classify(None, None), Ownership::Vacant);
        assert_eq!(classify(None, Some("a")), Ownership::Conflict);
        assert_eq!(classify(Some("a"), Some("b")), Ownership::Conflict);
        assert_eq!(classify(Some("a"), None), Ownership::Missing);
        assert_eq!(classify(Some("a"), Some("a")), Ownership::Owned);
    }

    #[test]
    fn agy_ownership_target_symlink_not_owned() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let link = root.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&src, &link).unwrap();
        assert!(!target_is_plain_dir(&link));
    }
}
