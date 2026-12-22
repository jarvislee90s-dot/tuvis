//! Antigravity 原生步骤元数据的有界只读解析。只解释经核对的字段，
//! 未知、重复、截断或溢出时不生成对应事实。
#[derive(Clone, Copy)]
pub(crate) enum Field<'a> {
    Num(u64),
    Bytes(&'a [u8]),
}
pub(crate) struct Message<'a>(Vec<(u64, Field<'a>)>);
pub(crate) fn varint(input: &mut &[u8]) -> Option<u64> {
    let mut n = 0;
    for shift in (0..=63).step_by(7) {
        let (&byte, tail) = input.split_first()?;
        *input = tail;
        if shift == 63 && byte > 1 {
            return None;
        }
        n |= u64::from(byte & 127) << shift;
        if byte < 128 {
            return Some(n);
        }
    }
    None
}
impl<'a> Message<'a> {
    pub(crate) fn parse(mut input: &'a [u8]) -> Option<Self> {
        let mut fields = Vec::new();
        while !input.is_empty() {
            let key = varint(&mut input)?;
            if key < 8 || key > u32::MAX as u64 || fields.len() >= 4096 {
                return None;
            }
            let value = match key & 7 {
                0 => Field::Num(varint(&mut input)?),
                2 => {
                    let len = usize::try_from(varint(&mut input)?).ok()?;
                    let (data, next) = input.split_at_checked(len)?;
                    input = next;
                    Field::Bytes(data)
                }
                1 | 5 => {
                    input = input.get(if key & 7 == 1 { 8.. } else { 4.. })?;
                    continue;
                }
                _ => return None,
            };
            fields.push((key >> 3, value));
        }
        Some(Self(fields))
    }
    pub(crate) fn get(&self, id: u64) -> Option<Field<'a>> {
        let mut hits = self.0.iter().filter(|(key, _)| *key == id);
        let value = hits.next()?.1;
        hits.next().is_none().then_some(value)
    }
    pub(crate) fn num(&self, id: u64) -> Option<i64> {
        match self.get(id)? {
            Field::Num(n) => n.try_into().ok(),
            _ => None,
        }
    }
    pub(crate) fn bytes(&self, id: u64) -> Option<&'a [u8]> {
        match self.get(id)? {
            Field::Bytes(b) => Some(b),
            _ => None,
        }
    }
    pub(crate) fn sub(&self, id: u64) -> Option<Self> {
        Self::parse(self.bytes(id)?)
    }
    pub(crate) fn has(&self, id: u64) -> bool {
        self.0.iter().any(|(key, _)| *key == id)
    }
    // Timestamp 和 Duration 均为 int64 秒 + int32 纳秒。拒绝负值、溢出及非法重复字段。
    pub(crate) fn millis(&self, id: u64) -> Option<i64> {
        let t = self.sub(id)?;
        let s = if t.has(1) { t.num(1)? } else { 0 };
        let ns = if t.has(2) { t.num(2)? } else { 0 };
        if ns >= 1_000_000_000 {
            return None;
        }
        s.checked_mul(1000)?
            .checked_add(ns / 1_000_000)
            .filter(|v| *v > 0)
    }
}
