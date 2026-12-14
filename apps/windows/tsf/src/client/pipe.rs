//! `cfg(windows)`：打开 Server 的命名管道，得到一条双工流交给 [`EngineClient`](super::EngineClient)。
//!
//! 管道名按用户与登录会话算（[`qingjian_platform::pipe`]）；连上先认对面是不是我们的 Server，
//! 认不出来按连不上处理（#699）：抢先占了管道名的别的进程拿不到按键与光标前文。

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, RawHandle};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED,
    ERROR_PIPE_BUSY, ERROR_PIPE_NOT_CONNECTED, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, ReadFile, WriteFile};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows::core::{HSTRING, PCWSTR};

use qingjian_platform::pipe::{CLIENT_ACCESS, CLIENT_QOS, UserSid, pipe_name, server_is_trusted};

use crate::com::service::launch::server_exe;

/// 实例都被占着时等一个可用实例的超时（毫秒）与重试次数。要短：这里在应用 UI 线程上，等久了会卡住窗口消息循环。
const BUSY_WAIT_MS: u32 = 50;
const BUSY_RETRIES: u32 = 1;

/// 常规读写超时（毫秒）：覆盖正常词库/重排抖动，同时严控在宿主 UI 线程阻塞上限内，避免整窗未响应或被 TSF 看门狗切走。
const IO_TIMEOUT_MS: u32 = 300;

/// 切走输入法时临时通知 Server 收状态条的快速超时（毫秒）：尽力投递，绝不拖慢切换输入法。
const QUICK_IO_TIMEOUT_MS: u32 = 50;

/// 持有手动重置的事件句柄，供重叠 I/O 等待完成；析构时关闭。
struct EventHandle(HANDLE);

// SAFETY: `CreateEventW` 创建的内核事件句柄无线程亲和性，配合 `&mut self` 读写与 `Drop` 关闭满足 `Send`。
unsafe impl Send for EventHandle {}

impl EventHandle {
    fn new() -> io::Result<Self> {
        let handle = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(win_err)?;
        Ok(Self(handle))
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for EventHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// 连好的命名管道（以 `FILE_FLAG_OVERLAPPED` 打开并自带读写超时）。
///
/// 对端关闭时读到 EOF；超时后取消并等待内核收回本次重叠请求再返回 `TimedOut`，
/// 绝不在未完成取消前弹出栈上缓冲；`flush` 是空操作（管道上 `FlushFileBuffers` 会阻塞到对端读完）。
pub struct PipeStream {
    file: File,

    event: EventHandle,

    timeout_ms: u32,
}

impl PipeStream {
    fn new(file: File, timeout_ms: u32) -> io::Result<Self> {
        Ok(Self {
            file,
            event: EventHandle::new()?,
            timeout_ms,
        })
    }

    fn finish_overlapped(
        &self,
        started: windows::core::Result<()>,
        overlapped: *const OVERLAPPED,
        eof_on_broken_pipe: bool,
    ) -> io::Result<usize> {
        let handle = HANDLE(self.file.as_raw_handle());
        match started {
            Ok(()) => {
                let mut transferred = 0u32;
                match unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, true) } {
                    Ok(()) => Ok(transferred as usize),
                    Err(error) if eof_on_broken_pipe && is_pipe_eof(&error) => Ok(0),
                    Err(error) => Err(win_err(error)),
                }
            }
            Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {
                self.wait_overlapped(handle, overlapped, eof_on_broken_pipe)
            }
            Err(error) if eof_on_broken_pipe && is_pipe_eof(&error) => Ok(0),
            Err(error) => Err(win_err(error)),
        }
    }

    fn wait_overlapped(
        &self,
        handle: HANDLE,
        overlapped: *const OVERLAPPED,
        eof_on_broken_pipe: bool,
    ) -> io::Result<usize> {
        match unsafe { WaitForSingleObject(self.event.raw(), self.timeout_ms) } {
            WAIT_OBJECT_0 => {
                let mut transferred = 0u32;
                match unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, false) } {
                    Ok(()) => Ok(transferred as usize),
                    Err(error) if eof_on_broken_pipe && is_pipe_eof(&error) => Ok(0),
                    Err(error) => Err(win_err(error)),
                }
            }
            WAIT_TIMEOUT => {
                // 必须等内核彻底结束这次重叠 I/O，才能安全弹出栈上的 `OVERLAPPED` 与读写切片。
                let _ = unsafe { CancelIoEx(handle, Some(overlapped)) };
                let mut transferred = 0u32;
                match unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, true) } {
                    // 取消落地前恰好完成：结果有效，直接返回避免破坏帧边界。
                    Ok(()) => Ok(transferred as usize),
                    Err(error) if is_aborted(&error) => Err(timeout_err()),
                    Err(error) if eof_on_broken_pipe && is_pipe_eof(&error) => Ok(0),
                    Err(error) => Err(win_err(error)),
                }
            }
            _ => {
                let wait_error = io::Error::last_os_error();
                let _ = unsafe { CancelIoEx(handle, Some(overlapped)) };
                let mut transferred = 0u32;
                let _ = unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, true) };
                Err(wait_error)
            }
        }
    }
}

impl AsRawHandle for PipeStream {
    fn as_raw_handle(&self) -> RawHandle {
        self.file.as_raw_handle()
    }
}

impl Read for PipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(i32::MAX as usize);
        let chunk = &mut buf[..len];
        unsafe { ResetEvent(self.event.raw()) }.map_err(win_err)?;
        let mut overlapped = OVERLAPPED {
            hEvent: self.event.raw(),
            ..Default::default()
        };
        let ov = &raw mut overlapped;
        let handle = HANDLE(self.file.as_raw_handle());
        let started = unsafe { ReadFile(handle, Some(chunk), None, Some(ov)) };
        self.finish_overlapped(started, ov.cast_const(), true)
    }
}

impl Write for PipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(i32::MAX as usize);
        let chunk = &buf[..len];
        unsafe { ResetEvent(self.event.raw()) }.map_err(win_err)?;
        let mut overlapped = OVERLAPPED {
            hEvent: self.event.raw(),
            ..Default::default()
        };
        let ov = &raw mut overlapped;
        let handle = HANDLE(self.file.as_raw_handle());
        let started = unsafe { WriteFile(handle, Some(chunk), None, Some(ov)) };
        self.finish_overlapped(started, ov.cast_const(), false)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn is_aborted(error: &windows::core::Error) -> bool {
    error.code() == ERROR_OPERATION_ABORTED.to_hresult()
}

fn timeout_err() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "named pipe I/O timed out")
}

fn is_pipe_eof(error: &windows::core::Error) -> bool {
    let code = error.code();
    code == ERROR_BROKEN_PIPE.to_hresult()
        || code == ERROR_HANDLE_EOF.to_hresult()
        || code == ERROR_PIPE_NOT_CONNECTED.to_hresult()
}

fn win_err(error: windows::core::Error) -> io::Error {
    let code = error.code();
    if code == ERROR_BROKEN_PIPE.to_hresult() || code == ERROR_PIPE_NOT_CONNECTED.to_hresult() {
        io::Error::new(io::ErrorKind::BrokenPipe, error)
    } else {
        io::Error::other(error)
    }
}

/// 连本用户、本登录会话的 Server，并确认对面就是 DLL 同目录的 `qingjian-server.exe`。
pub fn connect_default() -> io::Result<PipeStream> {
    connect_default_with(BUSY_RETRIES, IO_TIMEOUT_MS)
}

/// 快速模式连接：不等待忙实例、使用极短超时，用于切走输入法时单向通知 Server 收状态条。
pub(crate) fn connect_default_quick() -> io::Result<PipeStream> {
    connect_default_with(0, QUICK_IO_TIMEOUT_MS)
}

fn connect_default_with(busy_retries: u32, timeout_ms: u32) -> io::Result<PipeStream> {
    let me = UserSid::current()?;
    let expected = server_exe()
        .ok_or_else(|| io::Error::other("cannot locate qingjian-server.exe next to the DLL"))?;
    let stream = connect_with_timeout(&pipe_name(&me)?, busy_retries, timeout_ms)?;
    if !server_is_trusted(HANDLE(stream.as_raw_handle()), &expected, &me) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the pipe server is not our qingjian-server",
        ));
    }
    Ok(stream)
}

/// 打开管道。只要读 + 写数据的权限，模拟级别只给识别级（见 [`CLIENT_ACCESS`]、[`CLIENT_QOS`]）。
pub fn connect(name: &str) -> io::Result<PipeStream> {
    connect_with_timeout(name, BUSY_RETRIES, IO_TIMEOUT_MS)
}

fn connect_with_timeout(name: &str, busy_retries: u32, timeout_ms: u32) -> io::Result<PipeStream> {
    let mut attempts = 0;
    loop {
        match OpenOptions::new()
            .access_mode(CLIENT_ACCESS)
            .security_qos_flags(CLIENT_QOS)
            .custom_flags(FILE_FLAG_OVERLAPPED.0)
            .share_mode(0)
            .open(name)
        {
            Ok(file) => return PipeStream::new(file, timeout_ms),
            Err(error)
                if error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32)
                    && attempts < busy_retries =>
            {
                attempts += 1;
                let _ = unsafe { WaitNamedPipeW(&HSTRING::from(name), BUSY_WAIT_MS) };
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, HANDLE};
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows::core::HSTRING;

    use super::connect_with_timeout;

    fn test_pipe_name(label: &str) -> String {
        format!(r"\\.\pipe\qingjian-tsf-pipe-{}-{label}", std::process::id())
    }

    fn spawn_pipe_server(
        name: String,
        buffer_size: u32,
        handler: impl FnOnce(File) + Send + 'static,
    ) -> (mpsc::Receiver<()>, thread::JoinHandle<()>) {
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let thread = thread::spawn(move || {
            let handle = unsafe {
                CreateNamedPipeW(
                    &HSTRING::from(name.as_str()),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    1,
                    buffer_size,
                    buffer_size,
                    0,
                    None,
                )
            };
            assert!(!handle.is_invalid(), "CreateNamedPipeW failed");
            let file = unsafe { File::from_raw_handle(handle.0) };
            ready_tx.send(()).unwrap();
            let connected = unsafe { ConnectNamedPipe(handle, None) };
            if let Err(error) = connected {
                assert_eq!(
                    error.code(),
                    ERROR_PIPE_CONNECTED.to_hresult(),
                    "ConnectNamedPipe failed: {error}"
                );
            }
            handler(file);
        });
        (ready_rx, thread)
    }

    #[test]
    fn overlapped_pipe_round_trips_read_and_write() {
        let name = test_pipe_name("roundtrip");
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let (ready, server) = spawn_pipe_server(name.clone(), 4096, move |mut file| {
            let mut req = [0u8; 4];
            file.read_exact(&mut req).unwrap();
            assert_eq!(&req, b"ping");
            file.write_all(b"pong").unwrap();
            let _ = done_rx.recv();
            let _ = unsafe { DisconnectNamedPipe(HANDLE(file.as_raw_handle())) };
        });
        ready.recv().unwrap();

        let mut client = connect_with_timeout(&name, 1, 500).unwrap();
        client.write_all(b"ping").unwrap();
        client.flush().unwrap();
        let mut resp = [0u8; 4];
        client.read_exact(&mut resp).unwrap();
        assert_eq!(&resp, b"pong");
        let _ = done_tx.send(());
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn overlapped_pipe_read_returns_eof_when_server_closes() {
        let name = test_pipe_name("eof");
        let (ready, server) = spawn_pipe_server(name.clone(), 4096, |file| {
            let _ = unsafe { DisconnectNamedPipe(HANDLE(file.as_raw_handle())) };
        });
        ready.recv().unwrap();

        let mut client = connect_with_timeout(&name, 1, 500).unwrap();
        let mut buf = [0u8; 8];
        let read = client.read(&mut buf).unwrap();
        assert_eq!(read, 0);
        server.join().unwrap();
    }

    #[test]
    fn overlapped_pipe_read_times_out_when_server_stalls() {
        let name = test_pipe_name("read-timeout");
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (ready, server) = spawn_pipe_server(name.clone(), 4096, move |file| {
            let _ = release_rx.recv();
            drop(file);
        });
        ready.recv().unwrap();

        let mut client = connect_with_timeout(&name, 1, 80).unwrap();
        let started = Instant::now();
        let mut buf = [0u8; 16];
        let error = client.read(&mut buf).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "read timeout took too long: {:?}",
            started.elapsed()
        );

        let _ = release_tx.send(());
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn overlapped_pipe_write_times_out_when_server_stops_reading() {
        let name = test_pipe_name("write-timeout");
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (ready, server) = spawn_pipe_server(name.clone(), 512, move |file| {
            let _ = release_rx.recv();
            drop(file);
        });
        ready.recv().unwrap();

        let mut client = connect_with_timeout(&name, 1, 80).unwrap();
        let chunk = [0x5Au8; 4096];
        let mut timed_out = false;
        let started = Instant::now();
        for _ in 0..64 {
            match client.write(&chunk) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                    timed_out = true;
                    break;
                }
                Err(error) => panic!("unexpected write error: {error}"),
            }
        }
        assert!(timed_out, "write should time out when server stops reading");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "write timeout took too long: {:?}",
            started.elapsed()
        );

        let _ = release_tx.send(());
        drop(client);
        server.join().unwrap();
    }
}
