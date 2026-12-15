//! 只读光标探测会话：切模式或刚切进输入框时，经异步只读编辑会话量取真实光标的屏幕物理像素矩形
//! 并单向报给 Server 在光标上方短暂显示中 / 英状态；量不到真实光标时静默放弃，不回退鼠标位置。

use std::cell::Cell;
use std::rc::Rc;

use windows::Win32::UI::TextServices::{
    ITfContext, ITfEditSession, ITfEditSession_Impl, TF_ES_READ,
};
use windows::core::{Result, implement};

use super::anchor::caret_rect;
use crate::com::composition::Shared;
use crate::com::log::log;
use crate::com::service::SharedClient;

#[implement(ITfEditSession)]
struct CaretProbeSession {
    context: ITfContext,
    engine: SharedClient,
    shared: Rc<Shared>,
    seq: u64,
    current_seq: Rc<Cell<u64>>,
}

impl ITfEditSession_Impl for CaretProbeSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        crate::com::guard_ffi("CaretProbeSession::DoEditSession", Ok(()), || {
            if self.seq != self.current_seq.get()
                || !self.shared.foreground()
                || self.shared.composing()
                || self.shared.translating()
                || crate::com::context::keyboard_disabled(&self.context)
            {
                return Ok(());
            }
            let Some(rect) = caret_rect(&self.context, ec) else {
                return Ok(());
            };
            let result = {
                let Ok(mut guard) = self.engine.try_borrow_mut() else {
                    return Ok(());
                };
                guard.as_mut().map(|client| client.caret_indicator(rect))
            };
            if let Some(Err(error)) = result {
                log(&format!(
                    "caret indicator send failed, disconnecting and backing off reconnect: {error}"
                ));
                if let Ok(mut guard) = self.engine.try_borrow_mut() {
                    *guard = None;
                }
                crate::com::service::on_ipc_failure();
            }
            Ok(())
        })
    }
}

/// 请求一次异步只读会话测量真实光标位置并上报 Server。`Ok` 只表示会话请求已受理；
/// `seq` 与 `current_seq` 用于取消切离输入框或进入密码框后迟到执行的旧探测会话。
pub(crate) fn request_caret_probe(
    context: &ITfContext,
    client_id: u32,
    engine: SharedClient,
    shared: Rc<Shared>,
    seq: u64,
    current_seq: Rc<Cell<u64>>,
) -> Result<()> {
    let session = CaretProbeSession {
        context: context.clone(),
        engine,
        shared,
        seq,
        current_seq,
    };
    super::update::request(context, client_id, session.into(), TF_ES_READ)
}
