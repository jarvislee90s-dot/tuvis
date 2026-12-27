//! 预检与实际创建必须使用同一份 UTF-16 命令行（含末尾零）。
pub(super) fn encode(program: &std::path::Path, args: &[String]) -> Option<Vec<u16>> {
    fn wide_os(s: &std::ffi::OsStr) -> Vec<u16> {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            s.encode_wide().collect()
        }
        #[cfg(not(windows))]
        {
            s.to_string_lossy().encode_utf16().collect()
        }
    }
    fn append_arg(out: &mut Vec<u16>, arg: &[u16], force_quote: bool) {
        if arg.contains(&0) {
            return;
        }
        // 外层引号只由强制/空/空白决定；内嵌双引号即使无空白也只做反斜杠转义。
        let wrap = force_quote
            || arg.is_empty()
            || arg.iter().any(|u| *u == b' ' as u16 || *u == b'\t' as u16);
        if wrap {
            out.push(b'"' as u16);
        }
        let mut slashes = 0usize;
        for &unit in arg {
            if unit == b'\\' as u16 {
                slashes += 1;
            } else if unit == b'"' as u16 {
                out.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2 + 1));
                out.push(unit);
                slashes = 0;
            } else {
                out.extend(std::iter::repeat_n(b'\\' as u16, slashes));
                out.push(unit);
                slashes = 0;
            }
        }
        if wrap {
            out.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
            out.push(b'"' as u16);
        } else {
            out.extend(std::iter::repeat_n(b'\\' as u16, slashes));
        }
    }
    let program = wide_os(program.as_os_str());
    if program.contains(&0) {
        return None;
    }
    let mut units = Vec::new();
    // Rust Windows Command 对程序路径（argv[0]）总是加引号，即使路径无空白。
    append_arg(&mut units, &program, true);
    for arg in args {
        if arg.contains('\0') {
            return None;
        }
        units.push(b' ' as u16);
        append_arg(&mut units, &arg.encode_utf16().collect::<Vec<_>>(), false);
    }
    if units.contains(&0) {
        return None;
    }
    units.push(0);
    Some(units)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn agy_r6_t13_03_platform_reap_windows_encoding() {
        let program = Path::new(r"C:\工作 区\agy.exe");
        let line = encode(
            program,
            &[
                "".into(),
                "😀".into(),
                "a b\\".into(),
                "a\\\"b".into(),
                "x\ty".into(),
            ],
        )
        .unwrap();
        assert_eq!(
            String::from_utf16(&line).unwrap(),
            concat!(
                r#""C:\工作 区\agy.exe" "" 😀 "a b\\" a\\\"b "#,
                "\"x\ty\"\0"
            )
        );
        let base = encode(program, &[]).unwrap().len();
        for n in [32767usize, 32768] {
            assert_eq!(
                encode(program, &["x".repeat(n - base - 1)]).unwrap().len(),
                n
            );
        }
        assert!(encode(program, &["x\0y".into()]).is_none());
    }
}
