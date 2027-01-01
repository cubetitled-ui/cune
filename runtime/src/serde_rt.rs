//! Pure-Rust JSON/TOML/CSV field parsing helpers for LLVM-generated serializers.

use std::ffi::{c_char, c_void};
use crate::string::{cstr_to_str, track_cstr_bytes, track_string};
use crate::collections::{CuneArr, cune_arr_new_cap, cune_arr_push_ptr};

pub struct CuneParser {
    bytes: Vec<u8>,
    pos: usize,
    eof_err: bool,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_parser_new(s: *const c_char) -> *mut CuneParser {
    let rs = unsafe { cstr_to_str(s) };
    Box::into_raw(Box::new(CuneParser { bytes: rs.as_bytes().to_vec(), pos: 0, eof_err: false }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_parser_had_error(p: *mut CuneParser) -> bool {
    if p.is_null() {
        return true;
    }
    unsafe { (*p).eof_err }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_parser_free(p: *mut CuneParser) {
    if !p.is_null() {
        unsafe { drop(Box::from_raw(p)) };
    }
}

fn skip_ws(p: &mut CuneParser) {
    while p.pos < p.bytes.len() && p.bytes[p.pos].is_ascii_whitespace() {
        p.pos += 1;
    }
}

fn is_delim(b: u8) -> bool {
    b == b',' || b == b'}' || b == b']' || b.is_ascii_whitespace()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_json_expect_obj_start(p: *mut CuneParser) -> bool {
    let p = unsafe { &mut *p };
    skip_ws(p);
    if p.pos < p.bytes.len() && p.bytes[p.pos] == b'{' {
        p.pos += 1;
        true
    } else {
        false
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_json_at_obj_end(p: *mut CuneParser) -> bool {
    let p = unsafe { &mut *p };
    skip_ws(p);
    if p.pos >= p.bytes.len() {
        p.eof_err = true;
        return true;
    }
    if p.bytes[p.pos] == b',' {
        p.pos += 1;
        skip_ws(p);
        if p.pos >= p.bytes.len() {
            p.eof_err = true;
            return true;
        }
        if p.bytes[p.pos] == b'}' {
            p.eof_err = true;
            p.pos += 1;
            return true;
        }
    }
    if p.bytes[p.pos] == b'}' {
        p.pos += 1;
        true
    } else {
        false
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_json_expect_colon(p: *mut CuneParser) -> bool {
    let p = unsafe { &mut *p };
    skip_ws(p);
    if p.pos < p.bytes.len() && p.bytes[p.pos] == b':' {
        p.pos += 1;
        skip_ws(p);
        true
    } else {
        false
    }
}

fn parse_hex4(bytes: &[u8], pos: usize) -> Option<u16> {
    if pos + 4 > bytes.len() {
        return None;
    }
    let s = std::str::from_utf8(&bytes[pos..pos + 4]).ok()?;
    u16::from_str_radix(s, 16).ok()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_json_parse_str(p: *mut CuneParser, ok: *mut bool) -> *const c_char {
    let p = unsafe { &mut *p };
    skip_ws(p);
    if p.pos >= p.bytes.len() || p.bytes[p.pos] != b'"' {
        unsafe { *ok = false };
        return std::ptr::null();
    }
    p.pos += 1;
    let mut out = Vec::new();
    while p.pos < p.bytes.len() && p.bytes[p.pos] != b'"' {
        if p.bytes[p.pos] == b'\\' {
            p.pos += 1;
            if p.pos >= p.bytes.len() {
                unsafe { *ok = false };
                return std::ptr::null();
            }
            match p.bytes[p.pos] {
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'b' => out.push(0x08),
                b'f' => out.push(0x0C),
                b'"' => out.push(b'"'),
                b'\\' => out.push(b'\\'),
                b'/' => out.push(b'/'),
                b'u' => {
                    let Some(u1) = parse_hex4(&p.bytes, p.pos + 1) else {
                        unsafe { *ok = false };
                        return std::ptr::null();
                    };
                    p.pos += 4;
                    let ch = if (0xD800..=0xDBFF).contains(&u1) {
                        if p.pos + 2 >= p.bytes.len() || p.bytes[p.pos + 1] != b'\\' || p.bytes[p.pos + 2] != b'u' {
                            unsafe { *ok = false };
                            return std::ptr::null();
                        }
                        let Some(u2) = parse_hex4(&p.bytes, p.pos + 3) else {
                            unsafe { *ok = false };
                            return std::ptr::null();
                        };
                        if !(0xDC00..=0xDFFF).contains(&u2) {
                            unsafe { *ok = false };
                            return std::ptr::null();
                        }
                        p.pos += 6;
                        let cp = 0x10000 + (((u1 as u32 - 0xD800) << 10) | (u2 as u32 - 0xDC00));
                        char::from_u32(cp)
                    } else {
                        char::from_u32(u1 as u32)
                    };
                    let Some(c) = ch else {
                        unsafe { *ok = false };
                        return std::ptr::null();
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                }
                _ => {
                    unsafe { *ok = false };
                    return std::ptr::null();
                }
            }
        } else {
            out.push(p.bytes[p.pos]);
        }
        p.pos += 1;
    }
    if p.pos >= p.bytes.len() || p.bytes[p.pos] != b'"' {
        unsafe { *ok = false };
        return std::ptr::null();
    }
    p.pos += 1;
    unsafe { *ok = true };
    track_string(String::from_utf8_lossy(&out).into_owned())
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_json_parse_int(p: *mut CuneParser, ok: *mut bool) -> i64 {
    let p = unsafe { &mut *p };
    skip_ws(p);
    let start = p.pos;
    if p.pos < p.bytes.len() && p.bytes[p.pos] == b'-' {
        p.pos += 1;
    }
    while p.pos < p.bytes.len() && p.bytes[p.pos].is_ascii_digit() {
        p.pos += 1;
    }
    if p.pos == start || (p.pos < p.bytes.len() && !is_delim(p.bytes[p.pos])) {
        unsafe { *ok = false };
        return 0;
    }
    let s = std::str::from_utf8(&p.bytes[start..p.pos]).unwrap_or("");
    match s.parse::<i64>() {
        Ok(v) => {
            unsafe { *ok = true };
            v
        }
        Err(_) => {
            unsafe { *ok = false };
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_json_parse_float(p: *mut CuneParser, ok: *mut bool) -> f64 {
    let p = unsafe { &mut *p };
    skip_ws(p);
    let start = p.pos;
    while p.pos < p.bytes.len() && !is_delim(p.bytes[p.pos]) {
        p.pos += 1;
    }
    let s = std::str::from_utf8(&p.bytes[start..p.pos]).unwrap_or("");
    match s.parse::<f64>() {
        Ok(v) => {
            unsafe { *ok = true };
            v
        }
        Err(_) => {
            unsafe { *ok = false };
            0.0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_json_parse_bool(p: *mut CuneParser, ok: *mut bool) -> bool {
    let p = unsafe { &mut *p };
    skip_ws(p);
    if p.bytes[p.pos..].starts_with(b"true") && (p.pos + 4 == p.bytes.len() || is_delim(p.bytes[p.pos + 4])) {
        p.pos += 4;
        unsafe { *ok = true };
        true
    } else if p.bytes[p.pos..].starts_with(b"false") && (p.pos + 5 == p.bytes.len() || is_delim(p.bytes[p.pos + 5])) {
        p.pos += 5;
        unsafe { *ok = true };
        false
    } else {
        unsafe { *ok = false };
        false
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_json_consume_null(p: *mut CuneParser) -> bool {
    let p = unsafe { &mut *p };
    skip_ws(p);
    if p.bytes[p.pos..].starts_with(b"null") && (p.pos + 4 == p.bytes.len() || is_delim(p.bytes[p.pos + 4])) {
        p.pos += 4;
        true
    } else {
        false
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_json_skip_value(p: *mut CuneParser, ok: *mut bool) -> *const c_char {
    let p = unsafe { &mut *p };
    skip_ws(p);
    let start = p.pos;
    if p.pos >= p.bytes.len() {
        unsafe { *ok = false };
        return std::ptr::null();
    }
    match p.bytes[p.pos] {
        b'"' => {
            let mut sub_ok = false;
            let _ = cune_json_parse_str(p, &mut sub_ok);
            unsafe { *ok = sub_ok };
        }
        b'{' | b'[' => {
            let mut stack: Vec<u8> = vec![if p.bytes[p.pos] == b'{' { b'}' } else { b']' }];
            p.pos += 1;
            while p.pos < p.bytes.len() && !stack.is_empty() {
                let b = p.bytes[p.pos];
                if b == b'"' {
                    let mut sub_ok = false;
                    let _ = cune_json_parse_str(p, &mut sub_ok);
                    if !sub_ok {
                        unsafe { *ok = false };
                        return std::ptr::null();
                    }
                    continue;
                }
                if b == b'{' {
                    stack.push(b'}');
                } else if b == b'[' {
                    stack.push(b']');
                } else if b == b'}' || b == b']' {
                    if stack.pop() != Some(b) {
                        unsafe { *ok = false };
                        return std::ptr::null();
                    }
                }
                p.pos += 1;
            }
            unsafe { *ok = stack.is_empty() };
        }
        _ => {
            while p.pos < p.bytes.len() && !is_delim(p.bytes[p.pos]) {
                p.pos += 1;
            }
            unsafe { *ok = p.pos > start };
        }
    }
    let slice = String::from_utf8_lossy(&p.bytes[start..p.pos]).into_owned();
    track_string(slice)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_json_expect_arr_start(p: *mut CuneParser) -> bool {
    let p = unsafe { &mut *p };
    skip_ws(p);
    if p.pos < p.bytes.len() && p.bytes[p.pos] == b'[' {
        p.pos += 1;
        true
    } else {
        false
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_json_at_arr_end(p: *mut CuneParser) -> bool {
    let p = unsafe { &mut *p };
    skip_ws(p);
    if p.pos >= p.bytes.len() {
        p.eof_err = true;
        return true;
    }
    if p.bytes[p.pos] == b',' {
        p.pos += 1;
        skip_ws(p);
        if p.pos >= p.bytes.len() || p.bytes[p.pos] == b']' {
            p.eof_err = true;
            if p.pos < p.bytes.len() {
                p.pos += 1;
            }
            return true;
        }
    }
    if p.bytes[p.pos] == b']' {
        p.pos += 1;
        true
    } else {
        false
    }
}

// ── Simple JSON/TOML/CSV helpers returning key-value map for LLVM codegen ──

#[unsafe(no_mangle)]
pub extern "C" fn cune_csv_parse_row(p: *mut CuneParser, ok: *mut bool) -> *mut CuneArr {
    let p = unsafe { &mut *p };
    while p.pos < p.bytes.len() && (p.bytes[p.pos] == b'\r' || p.bytes[p.pos] == b'\n') {
        p.pos += 1;
    }
    if p.pos >= p.bytes.len() {
        unsafe { *ok = true };
        return std::ptr::null_mut();
    }
    let arr = cune_arr_new_cap(std::mem::size_of::<*const c_char>(), 8);
    let bytes = &p.bytes;
    let blen = bytes.len();
    loop {
        let s: *const c_char;
        if p.pos < blen && bytes[p.pos] == b'"' {
            p.pos += 1;
            let start = p.pos;
            let mut has_escape = false;
            let mut closed = false;
            let mut end = start;
            while p.pos < blen {
                if bytes[p.pos] == b'"' {
                    if p.pos + 1 < blen && bytes[p.pos + 1] == b'"' {
                        has_escape = true;
                        p.pos += 2;
                    } else {
                        end = p.pos;
                        p.pos += 1;
                        closed = true;
                        break;
                    }
                } else {
                    p.pos += 1;
                }
            }
            if !closed {
                unsafe { *ok = false };
                return std::ptr::null_mut();
            }
            if !has_escape {
                s = track_cstr_bytes(&bytes[start..end]);
            } else {
                let mut field = Vec::with_capacity(end - start);
                let mut i = start;
                while i < end {
                    if bytes[i] == b'"' && i + 1 < end && bytes[i + 1] == b'"' {
                        field.push(b'"');
                        i += 2;
                    } else {
                        field.push(bytes[i]);
                        i += 1;
                    }
                }
                s = track_cstr_bytes(&field);
            }
        } else {
            let start = p.pos;
            while p.pos < blen
                && bytes[p.pos] != b','
                && bytes[p.pos] != b'\r'
                && bytes[p.pos] != b'\n'
            {
                p.pos += 1;
            }
            s = track_cstr_bytes(&bytes[start..p.pos]);
        }
        cune_arr_push_ptr(arr, s as usize);
        if p.pos >= blen {
            break;
        }
        if bytes[p.pos] == b',' {
            p.pos += 1;
        } else if bytes[p.pos] == b'\r' {
            p.pos += 1;
            if p.pos < blen && bytes[p.pos] == b'\n' {
                p.pos += 1;
            }
            break;
        } else if bytes[p.pos] == b'\n' {
            p.pos += 1;
            break;
        } else {
            unsafe { *ok = false };
            return std::ptr::null_mut();
        }
    }
    unsafe { *ok = true };
    arr
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_toml_next_key(p: *mut CuneParser, ok: *mut bool) -> *const c_char {
    let p = unsafe { &mut *p };
    loop {
        while p.pos < p.bytes.len()
            && matches!(p.bytes[p.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            p.pos += 1;
        }
        if p.pos < p.bytes.len() && p.bytes[p.pos] == b'#' {
            while p.pos < p.bytes.len() && p.bytes[p.pos] != b'\n' {
                p.pos += 1;
            }
            continue;
        }
        break;
    }
    if p.pos >= p.bytes.len() {
        unsafe { *ok = true };
        return std::ptr::null();
    }
    let key = if p.bytes[p.pos] == b'"' {
        let mut sub_ok = false;
        let k = cune_json_parse_str(p, &mut sub_ok);
        if !sub_ok {
            unsafe { *ok = false };
            return std::ptr::null();
        }
        k
    } else {
        let start = p.pos;
        while p.pos < p.bytes.len()
            && (p.bytes[p.pos].is_ascii_alphanumeric()
                || p.bytes[p.pos] == b'_'
                || p.bytes[p.pos] == b'-')
        {
            p.pos += 1;
        }
        if p.pos == start {
            unsafe { *ok = false };
            return std::ptr::null();
        }
        track_string(String::from_utf8_lossy(&p.bytes[start..p.pos]).into_owned())
    };
    while p.pos < p.bytes.len() && matches!(p.bytes[p.pos], b' ' | b'\t') {
        p.pos += 1;
    }
    if p.pos >= p.bytes.len() || p.bytes[p.pos] != b'=' {
        unsafe { *ok = false };
        return std::ptr::null();
    }
    p.pos += 1;
    while p.pos < p.bytes.len() && matches!(p.bytes[p.pos], b' ' | b'\t') {
        p.pos += 1;
    }
    unsafe { *ok = true };
    key
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_toml_skip_line(p: *mut CuneParser) {
    let p = unsafe { &mut *p };
    while p.pos < p.bytes.len() && p.bytes[p.pos] != b'\n' {
        p.pos += 1;
    }
    if p.pos < p.bytes.len() && p.bytes[p.pos] == b'\n' {
        p.pos += 1;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ptr_is_null(p: *const c_void) -> bool {
    p.is_null()
}
