//! 线程与文档焦点通知：
//! - `ITfThreadFocusSink`：跨窗口切焦点时向 Server 同步全局中英模式，并触发光标上方状态提示或失焦收起；
//! - `ITfThreadMgrEventSink`：同一线程内从一个输入框切到另一个输入框（含 Chromium 从页面空白区切入输入框）时
//!   触发光标上方状态提示，离开输入框时立刻收起残留提示。

use windows::Win32::UI::TextServices::{
    ITfContext, ITfDocumentMgr, ITfSource, ITfThreadFocusSink, ITfThreadFocusSink_Impl,
    ITfThreadMgr, ITfThreadMgrEventSink, ITfThreadMgrEventSink_Impl,
};
use windows::core::{Interface, Ref, Result, implement};

#[implement(ITfThreadFocusSink)]
struct ThreadFocusSink;

impl ITfThreadFocusSink_Impl for ThreadFocusSink_Impl {
    fn OnSetThreadFocus(&self) -> Result<()> {
        super::guard_ffi("OnSetThreadFocus", Ok(()), || {
            super::service::on_thread_focus(true);
            Ok(())
        })
    }

    fn OnKillThreadFocus(&self) -> Result<()> {
        super::guard_ffi("OnKillThreadFocus", Ok(()), || {
            super::service::on_thread_focus(false);
            Ok(())
        })
    }
}

#[implement(ITfThreadMgrEventSink)]
struct DocFocusSink;

impl ITfThreadMgrEventSink_Impl for DocFocusSink_Impl {
    fn OnInitDocumentMgr(&self, _pdim: Ref<ITfDocumentMgr>) -> Result<()> {
        Ok(())
    }

    fn OnUninitDocumentMgr(&self, _pdim: Ref<ITfDocumentMgr>) -> Result<()> {
        Ok(())
    }

    fn OnSetFocus(
        &self,
        pdimfocus: Ref<ITfDocumentMgr>,
        pdimprevfocus: Ref<ITfDocumentMgr>,
    ) -> Result<()> {
        super::guard_ffi("DocFocusSink::OnSetFocus", Ok(()), || {
            let focus = pdimfocus.ok().ok();
            let prev = pdimprevfocus.ok().ok();
            let focus_raw = focus.map(|dim| dim.as_raw() as usize);
            let prev_raw = prev.map(|dim| dim.as_raw() as usize);
            if focus_raw != prev_raw {
                let context = focus.and_then(|dim| unsafe { dim.GetTop().ok() });
                super::service::on_doc_focus(context);
            }
            Ok(())
        })
    }

    fn OnPushContext(&self, _pic: Ref<ITfContext>) -> Result<()> {
        Ok(())
    }

    fn OnPopContext(&self, _pic: Ref<ITfContext>) -> Result<()> {
        Ok(())
    }
}

/// 挂上线程焦点通知，返回 `(source, cookie)` 供 [`unadvise`]。
pub(super) fn advise(thread_mgr: &ITfThreadMgr) -> Result<(ITfSource, u32)> {
    let source: ITfSource = thread_mgr.cast()?;
    let sink: ITfThreadFocusSink = ThreadFocusSink.into();
    let cookie = unsafe { source.AdviseSink(&ITfThreadFocusSink::IID, &sink)? };
    Ok((source, cookie))
}

/// 挂上文档焦点通知，返回 `(source, cookie)` 供 [`unadvise`]。
pub(super) fn advise_doc(thread_mgr: &ITfThreadMgr) -> Result<(ITfSource, u32)> {
    let source: ITfSource = thread_mgr.cast()?;
    let sink: ITfThreadMgrEventSink = DocFocusSink.into();
    let cookie = unsafe { source.AdviseSink(&ITfThreadMgrEventSink::IID, &sink)? };
    Ok((source, cookie))
}

pub(super) fn unadvise(source: &ITfSource, cookie: u32) {
    let _ = unsafe { source.UnadviseSink(cookie) };
}
