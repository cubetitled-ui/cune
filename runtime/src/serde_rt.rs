//! Pure-Rust JSON/TOML/CSV field parsing helpers for LLVM-generated serializers.

use std::ffi::{c_char, c_void};
use crate::{cstr_to_str, track_string, CuneArr, cune_arr_new, cune_arr_push_raw};

pub struct CuneParser {
    bytes: Vec<u8>,
    pos: usize,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_parser_new(s: *const c_char) -> *mut CuneParser {
    let rs = unsafe { cstr_to_str(s) };
    Box::into_raw(Box::new(CuneParser { bytes: rs.as_bytes().to_vec(), pos: 0 }))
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
        return true;
    }
    if p.bytes[p.pos] == b',' {
        p.pos += 1;
        skip_ws(p);
    }
    if p.pos >= p.bytes.len() {
        return true;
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
                b => out.push(b),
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
            let open = p.bytes[p.pos];
            let close = if open == b'{' { b'}' } else { b']' };
            let mut depth = 1usize;
            p.pos += 1;
            while p.pos < p.bytes.len() && depth > 0 {
                if p.bytes[p.pos] == b'"' {
                    let mut sub_ok = false;
                    let _ = cune_json_parse_str(p, &mut sub_ok);
                    if !sub_ok {
                        unsafe { *ok = false };
                        return std::ptr::null();
                    }
                    continue;
                }
                if p.bytes[p.pos] == open {
                    depth += 1;
                } else if p.bytes[p.pos] == close {
                    depth -= 1;
                }
                p.pos += 1;
            }
            unsafe { *ok = depth == 0 };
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
        return true;
    }
    if p.bytes[p.pos] == b',' {
        p.pos += 1;
        skip_ws(p);
    }
    if p.pos < p.bytes.len() && p.bytes[p.pos] == b']' {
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
    let arr = cune_arr_new(std::mem::size_of::<*const c_char>());
    loop {
        let mut field = Vec::new();
        if p.pos < p.bytes.len() && p.bytes[p.pos] == b'"' {
            p.pos += 1;
            while p.pos < p.bytes.len() {
                if p.bytes[p.pos] == b'"' {
                    if p.pos + 1 < p.bytes.len() && p.bytes[p.pos + 1] == b'"' {
                        field.push(b'"');
                        p.pos += 2;
                    } else {
                        p.pos += 1;
                        break;
                    }
                } else {
                    field.push(p.bytes[p.pos]);
                    p.pos += 1;
                }
            }
        } else {
            while p.pos < p.bytes.len()
                && p.bytes[p.pos] != b','
                && p.bytes[p.pos] != b'\r'
                && p.bytes[p.pos] != b'\n'
            {
                field.push(p.bytes[p.pos]);
                p.pos += 1;
            }
        }
        let s = track_string(String::from_utf8_lossy(&field).into_owned());
        cune_arr_push_raw(arr, (&s as *const *const c_char).cast());
        if p.pos >= p.bytes.len() {
            break;
        }
        if p.bytes[p.pos] == b',' {
            p.pos += 1;
        } else if p.bytes[p.pos] == b'\r' {
            p.pos += 1;
            if p.pos < p.bytes.len() && p.bytes[p.pos] == b'\n' {
                p.pos += 1;
            }
            break;
        } else if p.bytes[p.pos] == b'\n' {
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
