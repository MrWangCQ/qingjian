//! 连 Server：激活 / 获焦时开会话，失败按 [`RECONNECT_INTERVAL`] 退避重试；转发出错或超时后断开并退避，避免卡住宿主 UI 线程。

use std::fmt;
use std::io;
use std::time::Instant;

use qingjian_platform::protocol::CodecError;
use windows::Win32::Foundation::ERROR_PIPE_BUSY;

use super::launch;
use super::{LAUNCH_GRACE, LAUNCH_RETRY_INTERVAL, RECONNECT_INTERVAL, TextService_Impl};
use crate::client::EngineClient;
use crate::client::pipe::connect_default;
use crate::com::log::log;
use crate::error::ClientError;

enum ConnectError {
    Io(io::Error),
    Client(ClientError),
}

impl ConnectError {
    /// Server 进程已经在运行只是正忙或无响应：拉起新进程无效，应直接退避并放行按键。
    fn server_unresponsive(&self) -> bool {
        match self {
            Self::Io(error) => {
                error.kind() == io::ErrorKind::TimedOut
                    || error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32)
            }
            Self::Client(ClientError::Codec(CodecError::Io(error))) => {
                error.kind() == io::ErrorKind::TimedOut
            }
            Self::Client(_) => false,
        }
    }
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Client(error) => error.fmt(f),
        }
    }
}

impl TextService_Impl {
    /// 连 Server 并开会话（会话号见 [`crate::com::session_id`]，带上宿主 exe 名）。
    pub(super) fn connect(&self) {
        let session = crate::com::session_id();
        let app = crate::com::host_app_name();
        let connected = connect_default()
            .map_err(ConnectError::Io)
            .and_then(|stream| {
                EngineClient::open(stream, session, app).map_err(ConnectError::Client)
            });
        match connected {
            Ok((client, input)) => {
                let Ok(mut guard) = self.engine.try_borrow_mut() else {
                    log("engine is already borrowed while connecting, dropping new client");
                    return;
                };
                *guard = Some(client);
                drop(guard);
                self.reconnect_after.set(None);
                self.launch_grace_until.set(None);
                self.launch_grace_logged.set(false);
                log("connected to server");
                // 按键行为设置随 `OpenSession` 的回包一起下来（DLL 不读配置文件，AppContainer 里读不到）。
                self.apply_input_settings(input);
            }
            Err(error) => {
                self.reconnect_after
                    .set(Some(Instant::now() + RECONNECT_INTERVAL));
                log(&format!("failed to connect to server: {error}"));
                // 管道忙或握手超时说明 Server 已经在跑只是正忙/无响应，不重复拉起，直接退避并放行按键。
                if error.server_unresponsive() {
                    self.launch_grace_until.set(None);
                    self.launch_grace_logged.set(false);
                    return;
                }
                // Server 只在登录时由「启动」文件夹拉起，中途挂了以前只能等下次登录；
                // 这里在后台线程起一次（进程内冷却 + 跨进程互斥体，不阻塞宿主 UI 线程）。
                match launch::launch_server() {
                    launch::LaunchOutcome::Requested | launch::LaunchOutcome::InFlight => {
                        // Server 起得快，用较短退避重连，既不错过就绪时机也不每键高频刷试连。
                        self.reconnect_after
                            .set(Some(Instant::now() + LAUNCH_RETRY_INTERVAL));
                        // 拉起在路上：给一小段宽限继续吞拼音键。只在这次断连里记一次（`is_none` 挡住），
                        // 别让每 5 秒一次的重试把宽限无限续下去——宽限到点必须真的放行。
                        if self.launch_grace_until.get().is_none() {
                            self.launch_grace_until
                                .set(Some(Instant::now() + LAUNCH_GRACE));
                            self.launch_grace_logged.set(false);
                        }
                    }
                    launch::LaunchOutcome::Refused => {
                        // 这个宿主里起不出 Server（登录界面 / 商店应用 / 找不到 exe）：
                        // 短期不会有 Server，宽限立即过期，字母直接放行——死键盘比漏字母难看。
                        self.launch_grace_until.set(Some(Instant::now()));
                    }
                }
            }
        }
    }

    /// 没连上就重连一次（退避窗口未过或引擎正被借用时跳过）。返回此刻是否连着。
    pub(super) fn ensure_connected(&self) -> bool {
        match self.engine.try_borrow() {
            Ok(guard) if guard.is_some() => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
        let backing_off = self
            .reconnect_after
            .get()
            .is_some_and(|deadline| Instant::now() < deadline);
        if backing_off {
            return false;
        }
        self.connect();
        let connected = self.engine.try_borrow().is_ok_and(|guard| guard.is_some());
        // 默认行为仍向重启后的 Server 报模式；配置了初始模式或应用记忆时以 Server 为准。
        if connected && self.shared.foreground() {
            if self
                .input_settings
                .get()
                .is_some_and(|input| input.restore_mode)
            {
                self.sync_mode_from_server();
            } else {
                self.report_mode();
            }
        }
        connected
    }

    /// 挂起退避重连并清掉拉起宽限，让断连或超时期间按键直接放行不卡死。
    pub(super) fn schedule_reconnect_backoff(&self) {
        self.reconnect_after
            .set(Some(Instant::now() + RECONNECT_INTERVAL));
        self.launch_grace_until.set(None);
        self.launch_grace_logged.set(false);
    }

    /// 转发失败或超时后断开并退避重连，避免卡死期间每个键继续阻塞宿主 UI 线程。
    pub(super) fn disconnect(&self) {
        if let Ok(mut guard) = self.engine.try_borrow_mut() {
            *guard = None;
        }
        self.schedule_reconnect_backoff();
        self.shared.end_composing();
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use qingjian_platform::protocol::CodecError;
    use windows::Win32::Foundation::ERROR_PIPE_BUSY;

    use super::ConnectError;
    use crate::error::ClientError;

    #[test]
    fn timeout_and_busy_pipe_are_classified_as_unresponsive() {
        assert!(
            ConnectError::Io(io::Error::new(io::ErrorKind::TimedOut, "timeout"))
                .server_unresponsive()
        );
        assert!(
            ConnectError::Io(io::Error::from_raw_os_error(ERROR_PIPE_BUSY.0 as i32))
                .server_unresponsive()
        );
        assert!(
            ConnectError::Client(ClientError::Codec(CodecError::Io(io::Error::new(
                io::ErrorKind::TimedOut,
                "open session timed out",
            ))))
            .server_unresponsive()
        );
        assert!(
            !ConnectError::Io(io::Error::new(io::ErrorKind::NotFound, "no pipe"))
                .server_unresponsive()
        );
        assert!(!ConnectError::Client(ClientError::Closed).server_unresponsive());
    }
}
