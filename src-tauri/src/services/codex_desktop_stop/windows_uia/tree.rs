//! 同一 MTA 内只读 RawView；不读取窗口标题、正文、输入框 Value 或任意按钮的 Name。
//! 对局部已知按钮名仅在 provider 内做精确等值查询，不把字符串带出 UIA。
use super::super::{MAX_WALK_DEPTH, MAX_WALK_NODES};
use super::{
    identity,
    windows_stop::{self, ButtonProperty, LoadedAnchorScan},
    Control, Denied, Profile, Scope,
};
use std::time::Instant;
use windows::core::Interface;
use windows::Win32::{
    Foundation::HWND,
    System::{
        Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_MULTITHREADED,
        },
        Ole::{
            SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetLBound,
            SafeArrayGetUBound, SafeArrayGetVartype,
        },
        Variant::{VARIANT, VT_BOOL, VT_I4},
    },
    UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationCondition, IUIAutomationElement as Element,
        IUIAutomationTreeWalker, TreeScope_Element, UIA_ButtonControlTypeId,
        UIA_ControlTypePropertyId, UIA_IsEnabledPropertyId, UIA_IsInvokePatternAvailablePropertyId,
        UIA_IsOffscreenPropertyId, UIA_NamePropertyId, UIA_PROPERTY_ID,
    },
};
pub(super) struct Apartment;
impl Apartment {
    pub fn enter() -> Result<Self, Denied> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(|_| Denied::Provider)?;
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}
pub(super) struct Reader {
    uia: IUIAutomation,
    walker: IUIAutomationTreeWalker,
}
pub(super) type Path = Vec<Vec<i32>>;
pub(super) struct Frame {
    pub host: identity::Host,
    pub culture: i32,
    pub visited: usize,
    pub buttons: usize,
    pub visible_invocable: usize,
    pub semantic: usize,
    pub semantic_paths: Vec<Path>,
    pub thread_seen: usize,
    pub turn_seen: usize,
    pub both_ancestors: usize,
    pub matches: Vec<(Path, Element)>,
    pub loaded: LoadedAnchorScan,
}
pub(super) enum Filter<'a> {
    Local {
        label: &'a str,
        id: &'a str,
        thread_anchor: &'a str,
        turn_anchor: &'a str,
    },
    Reviewed(&'a Scope, &'a Profile),
}
impl Filter<'_> {
    fn name(&self) -> &str {
        match self {
            Self::Local { label, .. } => label,
            Self::Reviewed(_, p) => p.button_name,
        }
    }
    fn id(&self) -> &str {
        match self {
            Self::Local { id, .. } => id,
            Self::Reviewed(_, p) => p.button_id,
        }
    }
    fn anchors(&self, id: &str) -> (bool, bool) {
        match self {
            Self::Local {
                thread_anchor,
                turn_anchor,
                ..
            } => (
                !id.is_empty() && id == *thread_anchor,
                !id.is_empty() && id == *turn_anchor,
            ),
            Self::Reviewed(s, p) => (
                id.strip_prefix(p.thread_prefix) == Some(s.thread.as_str()),
                id.strip_prefix(p.turn_prefix) == Some(s.turn.as_str()),
            ),
        }
    }
}
fn native<T>(r: windows::core::Result<T>) -> Result<T, Denied> {
    r.map_err(|_| Denied::Incomplete)
}
fn budget(d: Instant) -> Result<(), Denied> {
    if Instant::now() >= d {
        Err(Denied::Timeout)
    } else {
        Ok(())
    }
}
fn rid(n: &Element) -> Result<Vec<i32>, Denied> {
    unsafe {
        let a = native(n.GetRuntimeId())?;
        if a.is_null() {
            return Err(Denied::Incomplete);
        }
        let r = (|| {
            if SafeArrayGetDim(a) != 1 || native(SafeArrayGetVartype(a))? != VT_I4 {
                return Err(Denied::Incomplete);
            }
            let lo = native(SafeArrayGetLBound(a, 1))?;
            let hi = native(SafeArrayGetUBound(a, 1))?;
            if !(1..=64).contains(&(i64::from(hi) - i64::from(lo) + 1)) {
                return Err(Denied::Incomplete);
            }
            (lo..=hi)
                .map(|i| {
                    let mut v = 0i32;
                    native(SafeArrayGetElement(a, &i, (&mut v as *mut i32).cast()))?;
                    Ok(v)
                })
                .collect()
        })();
        let _ = SafeArrayDestroy(a);
        r
    }
}
// A successful null COM result is a genuine leaf. An HRESULT failure is NEVER end-of-tree.
fn step(w: &IUIAutomationTreeWalker, n: &Element, first: bool) -> Result<Option<Element>, Denied> {
    let mut out = std::ptr::null_mut();
    let hr = unsafe {
        let v = Interface::vtable(w);
        let f = if first {
            v.GetFirstChildElement
        } else {
            v.GetNextSiblingElement
        };
        f(w.as_raw(), n.as_raw(), &mut out)
    };
    native(hr.ok())?;
    Ok((!out.is_null()).then(|| unsafe { Element::from_raw(out) }))
}
impl Reader {
    pub fn new() -> Result<Self, Denied> {
        unsafe {
            let uia: IUIAutomation =
                native(CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))?;
            let walker = native(uia.RawViewWalker())?;
            Ok(Self { uia, walker })
        }
    }
    fn condition(&self, f: &Filter) -> Result<Option<IUIAutomationCondition>, Denied> {
        if f.name().is_empty() {
            return Ok(None);
        }
        native(unsafe {
            self.uia
                .CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(f.name()))
        })
        .map(Some)
    }
    fn is_name(n: &Element, condition: Option<&IUIAutomationCondition>) -> Result<bool, Denied> {
        let Some(c) = condition else { return Ok(false) };
        let xs = native(unsafe { n.FindAll(TreeScope_Element, c) })?;
        Ok(native(unsafe { xs.Length() })? == 1)
    }
    fn property_bool(
        n: &Element,
        p: UIA_PROPERTY_ID,
        ignore_default: bool,
    ) -> Result<Option<i16>, Denied> {
        let v = native(unsafe { n.GetCurrentPropertyValueEx(p, ignore_default) })?;
        // NotSupported is returned as a reserved IUnknown; do not turn it into VT_BOOL false.
        let p = unsafe { &v.Anonymous.Anonymous };
        Ok((p.vt == VT_BOOL).then(|| unsafe { p.Anonymous.boolVal.0 }))
    }
    fn button(n: &Element) -> Result<(bool, bool, bool, bool), Denied> {
        let role = native(unsafe { n.GetCurrentPropertyValueEx(UIA_ControlTypePropertyId, true) })?;
        let v = unsafe { &role.Anonymous.Anonymous };
        if v.vt != VT_I4 {
            return Err(Denied::Incomplete);
        }
        if unsafe { v.Anonymous.lVal } != UIA_ButtonControlTypeId.0 {
            return Ok((false, false, false, false));
        }
        windows_stop::required_button_flags(|prop, ignore_default| {
            let id = match prop {
                ButtonProperty::Enabled => UIA_IsEnabledPropertyId,
                ButtonProperty::Offscreen => UIA_IsOffscreenPropertyId,
                ButtonProperty::InvokeAvailable => UIA_IsInvokePatternAvailablePropertyId,
            };
            Self::property_bool(n, id, ignore_default)
        })
    }
    fn eligible(
        f: &Filter,
        n: &Element,
        id: &str,
        anc: &[String],
        cond: Option<&IUIAutomationCondition>,
        bits: (bool, bool, bool, bool),
    ) -> Result<(bool, bool, bool), Denied> {
        let (button, enabled, visible, invocable) = bits;
        if !button || (!f.id().is_empty() && id != f.id()) || !Self::is_name(n, cond)? {
            return Ok((false, false, false));
        }
        let a = anc.iter().map(String::as_str).collect::<Vec<_>>();
        let t = a.iter().position(|s| f.anchors(s).0);
        let u = a.iter().position(|s| f.anchors(s).1);
        let both = matches!((t,u),(Some(t),Some(u)) if t<u);
        let fits = match f {
            Filter::Local { .. } => both && enabled && visible && invocable,
            Filter::Reviewed(s, p) => super::super::windows_stop::matches_control(
                s,
                p,
                Control {
                    button,
                    enabled,
                    visible,
                    invocable,
                    id,
                    name: f.name(),
                    ancestor_ids: &a,
                },
            ),
        };
        Ok((true, both, fits))
    }
    pub fn frame(
        &self,
        host: &identity::Host,
        f: Filter<'_>,
        deadline: Instant,
    ) -> Result<Frame, Denied> {
        let hwnd = HWND(host.hwnd as *mut _);
        budget(deadline)?;
        let root = native(unsafe { self.uia.ElementFromHandle(hwnd) })?;
        if native(unsafe { root.CurrentNativeWindowHandle() })? != hwnd {
            return Err(Denied::Target);
        }
        let culture = native(unsafe { root.CurrentCulture() })?;
        let mut frame = Frame {
            host: host.clone(),
            culture,
            visited: 0,
            buttons: 0,
            visible_invocable: 0,
            semantic: 0,
            semantic_paths: Vec::new(),
            thread_seen: 0,
            turn_seen: 0,
            both_ancestors: 0,
            matches: vec![],
            loaded: LoadedAnchorScan::default(),
        };
        let mut walk = Walk {
            reader: self,
            cond: self.condition(&f)?,
            filter: f,
            anc: Vec::new(),
            frame: &mut frame,
        };
        super::windows_stop::walk_complete(
            &mut walk,
            root,
            deadline,
            MAX_WALK_DEPTH,
            MAX_WALK_NODES,
        )?;
        if identity::host(hwnd)? != *host {
            return Err(Denied::Target);
        }
        budget(deadline)?;
        Ok(frame)
    }
    // After acquiring InvokePattern, re-read the *actual raw parent chain* on the same element,
    // not cached indexes or a second element found by name. No COM call after this proof except Invoke.
    #[cfg(feature = "codex-ordinary-native")]
    pub fn still_scoped(
        &self,
        frame: &Frame,
        s: &Scope,
        p: &Profile,
        d: Instant,
    ) -> Result<(), Denied> {
        let [(path, elem)] = frame.matches.as_slice() else {
            return Err(Denied::Ambiguous);
        };
        let f = Filter::Reviewed(s, p);
        let cond = self.condition(&f)?;
        let mut n = elem.clone();
        let mut names = Vec::new();
        for (i, expected) in path.iter().enumerate().rev() {
            budget(d)?;
            if rid(&n)? != *expected || native(unsafe { n.CurrentProcessId() })? as u32 != s.pid {
                return Err(Denied::Target);
            }
            let id = native(unsafe { n.CurrentAutomationId() })?.to_string();
            if id.len() > 2048 {
                return Err(Denied::Incomplete);
            }
            if LoadedAnchorScan::observes(p, &id)
                && windows_stop::required_bool(Self::property_bool(
                    &n,
                    UIA_IsOffscreenPropertyId,
                    true,
                )?)?
            {
                return Err(Denied::Target);
            }
            names.push(id);
            if i > 0 {
                n = native(unsafe { self.walker.GetParentElement(&n) })?;
            }
        }
        if native(unsafe { n.CurrentNativeWindowHandle() })?.0 as usize != s.hwnd
            || native(unsafe { n.CurrentCulture() })? != s.culture
        {
            return Err(Denied::Target);
        }
        names.reverse();
        let id = names.pop().ok_or(Denied::Incomplete)?;
        if !Self::eligible(&f, elem, &id, &names, cond.as_ref(), Self::button(elem)?)?.2 {
            return Err(Denied::Target);
        }
        if identity::host(HWND(s.hwnd as *mut _))? != frame.host {
            return Err(Denied::Target);
        }
        budget(d)
    }
}
struct Walk<'a> {
    reader: &'a Reader,
    cond: Option<IUIAutomationCondition>,
    filter: Filter<'a>,
    anc: Vec<String>,
    frame: &'a mut Frame,
}
impl super::windows_stop::Topology for Walk<'_> {
    type Node = Element;
    fn runtime(&mut self, n: &Element) -> Result<Vec<i32>, Denied> {
        if native(unsafe { n.CurrentProcessId() })? as u32 != self.frame.host.pid {
            return Err(Denied::Target);
        }
        rid(n)
    }
    fn child(&mut self, n: &Element) -> Result<Option<Element>, Denied> {
        step(&self.reader.walker, n, true)
    }
    fn sibling(&mut self, n: &Element) -> Result<Option<Element>, Denied> {
        step(&self.reader.walker, n, false)
    }
    fn enter(&mut self, n: &Element, path: &[Vec<i32>]) -> Result<(), Denied> {
        self.frame.visited += 1;
        let id = native(unsafe { n.CurrentAutomationId() })?.to_string();
        if id.len() > 2048 {
            return Err(Denied::Incomplete);
        }
        if let Filter::Reviewed(_, profile) = &self.filter {
            if LoadedAnchorScan::observes(profile, &id) {
                let visible = !windows_stop::required_bool(Reader::property_bool(
                    n,
                    UIA_IsOffscreenPropertyId,
                    true,
                )?)?;
                self.frame.loaded.observe(profile, &id, path, visible)?;
            }
        }
        let a = self.filter.anchors(&id);
        self.frame.thread_seen += usize::from(a.0);
        self.frame.turn_seen += usize::from(a.1);
        let bits = Reader::button(n)?;
        self.frame.buttons += usize::from(bits.0);
        self.frame.visible_invocable += usize::from(bits.1 && bits.2 && bits.3);
        let (sem, both, yes) =
            Reader::eligible(&self.filter, n, &id, &self.anc, self.cond.as_ref(), bits)?;
        self.frame.semantic += usize::from(sem);
        if sem && bits.1 && bits.2 && bits.3 && self.frame.semantic_paths.len() < 2 {
            self.frame.semantic_paths.push(path.to_vec());
        }
        self.frame.both_ancestors += usize::from(both);
        if yes && self.frame.matches.len() < 2 {
            self.frame.matches.push((path.to_vec(), n.clone()))
        }
        self.anc.push(id);
        Ok(())
    }
    fn leave(&mut self) {
        self.anc.pop();
    }
}
