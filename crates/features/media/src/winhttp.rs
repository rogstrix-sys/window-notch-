//! Minimal OS-native WinHTTP HTTPS GET helper (zero extra TLS binary bloat).

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use windows::core::{w, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE,
};

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            _ => {
                out.push('%');
                let hex = b"0123456789ABCDEF";
                out.push(hex[(b >> 4) as usize] as char);
                out.push(hex[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

pub fn https_get(host: &str, path_and_query: &str) -> Option<String> {
    unsafe {
        let session = WinHttpOpen(
            w!("IslandRS/0.1"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            None,
            None,
            0,
        );
        if session.is_null() {
            return None;
        }
        let host_w = wide(host);
        let conn = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), 443, 0);
        if conn.is_null() {
            let _ = WinHttpCloseHandle(session);
            return None;
        }
        let path_w = wide(path_and_query);
        let req = WinHttpOpenRequest(
            conn,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            None,
            None,
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if req.is_null() {
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return None;
        }

        let ok = WinHttpSendRequest(req, None, None, 0, 0, 0).is_ok()
            && WinHttpReceiveResponse(req, std::ptr::null_mut()).is_ok();

        let mut body = Vec::new();
        if ok {
            let mut status: u32 = 0;
            let mut status_len = std::mem::size_of::<u32>() as u32;
            let _ = WinHttpQueryHeaders(
                req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                None,
                Some(&mut status as *mut u32 as *mut core::ffi::c_void),
                &mut status_len,
                std::ptr::null_mut(),
            );
            if status == 200 {
                let mut avail = 0u32;
                while WinHttpQueryDataAvailable(req, &mut avail).is_ok() && avail > 0 {
                    let mut chunk = vec![0u8; avail as usize];
                    let mut read = 0u32;
                    if WinHttpReadData(
                        req,
                        chunk.as_mut_ptr() as *mut core::ffi::c_void,
                        avail,
                        &mut read,
                    )
                    .is_ok()
                        && read > 0
                    {
                        body.extend_from_slice(&chunk[..read as usize]);
                    } else {
                        break;
                    }
                    if body.len() > 512 * 1024 {
                        break;
                    }
                }
            }
        }

        let _ = WinHttpCloseHandle(req);
        let _ = WinHttpCloseHandle(conn);
        let _ = WinHttpCloseHandle(session);

        if body.is_empty() {
            None
        } else {
            String::from_utf8(body).ok()
        }
    }
}
