//! 还原受控 Command 的继承环境和 ConfigRoot::apply 的覆盖、删除。
//! 仅支持该固定构造路径，调用者不使用 env_clear。
use std::{ffi::OsStr, io, os::windows::ffi::OsStrExt, process::Command};
use windows::Win32::Globalization::{
    CompareStringOrdinal, CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN,
};

pub(super) fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let units: Vec<_> = value.encode_wide().collect();
    if units.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(units)
}

pub(super) fn block(cmd: &Command) -> io::Result<Vec<u16>> {
    let mut vars: Vec<(Vec<u16>, Vec<u16>)> = Vec::new();
    let inherited = std::env::vars_os().map(|(k, v)| (k, Some(v)));
    let changes = cmd
        .get_envs()
        .map(|(k, v)| (k.to_owned(), v.map(OsStr::to_owned)));
    for (key, value) in inherited.chain(changes) {
        let key = wide(&key)?;
        if key.is_empty() || key[1..].contains(&(b'=' as u16)) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut index = 0;
        while index < vars.len() {
            // SAFETY: 两个切片均为有效的 UTF-16 单元，沿用系统大小写排序。
            match unsafe { CompareStringOrdinal(&key, &vars[index].0, true) } {
                CSTR_EQUAL => {
                    vars.remove(index);
                    break;
                }
                CSTR_GREATER_THAN => index += 1,
                CSTR_LESS_THAN => break,
                _ => return Err(io::Error::last_os_error()),
            }
        }
        if let Some(value) = value {
            vars.insert(index, (key, wide(&value)?));
        }
    }
    let mut out = Vec::new();
    for (key, value) in vars {
        out.extend(key);
        out.push(b'=' as u16);
        out.extend(value);
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    Ok(out)
}
