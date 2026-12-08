//! Calendar time and time zones: `SYSTEMTIME` and `FILETIME` conversions,
//! local time, `GetTimeZoneInformation`. The clocks themselves
//! (`GetSystemTimeAsFileTime`, `QueryPerformanceCounter`, ticks) are
//! `sunset-linux-rt`'s.
//!
//! Local time is libc's (`localtime_r`: `TZ`, else `/etc/localtime`), so it
//! follows the same rules as every Linux program. `FileTimeToLocalFileTime`
//! uses the bias in force now, as Windows documents (not the one of the
//! date converted). The time zone's daylight saving rule is found by
//! looking for this year's two changes of UTC offset, then written as
//! Windows' "n-th weekday of the month" form (the fifth meaning the last).
//! shortcut: the zone's names are its abbreviations (`CET`, `CEST`), where
//! Windows has long names ("Romance Standard Time").

use windows_sys::Win32::Foundation::*;

use crate::files::EPOCH_SECONDS;
use crate::{KERNEL, exports, fail, put, win32};

/// `TIME_ZONE_INFORMATION` (windows-sys has it under a feature the workspace
/// does not build, `Win32_System_Time`; the layout is fixed).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct TIME_ZONE_INFORMATION {
    pub Bias: i32,
    pub StandardName: [u16; 32],
    pub StandardDate: SYSTEMTIME,
    pub StandardBias: i32,
    pub DaylightName: [u16; 32],
    pub DaylightDate: SYSTEMTIME,
    pub DaylightBias: i32,
}

/// `DYNAMIC_TIME_ZONE_INFORMATION`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct DYNAMIC_TIME_ZONE_INFORMATION {
    pub Bias: i32,
    pub StandardName: [u16; 32],
    pub StandardDate: SYSTEMTIME,
    pub StandardBias: i32,
    pub DaylightName: [u16; 32],
    pub DaylightDate: SYSTEMTIME,
    pub DaylightBias: i32,
    pub TimeZoneKeyName: [u16; 128],
    pub DynamicDaylightTimeDisabled: bool,
}

const _: () = assert!(size_of::<TIME_ZONE_INFORMATION>() == 172 && size_of::<DYNAMIC_TIME_ZONE_INFORMATION>() == 432);

const TICKS_PER_SECOND: i64 = 10_000_000;
const TICKS_PER_DAY: i64 = 86_400 * TICKS_PER_SECOND;
/// Days from 1601-01-01 to 1970-01-01.
const DAYS_1601_TO_1970: i64 = 134_774;

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian.
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// (year, month, day) to days since 1970-01-01.
pub(crate) fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from(if m > 2 { m - 3 } else { m + 9 });
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(crate) fn days_in_month(year: u16, month: u16) -> u16 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => 29,
        2 => 28,
        _ => 0,
    }
}

/// A SYSTEMTIME from FILETIME ticks.
pub(crate) fn to_system_time(ticks: i64) -> SYSTEMTIME {
    let days = ticks.div_euclid(TICKS_PER_DAY);
    let rest = ticks.rem_euclid(TICKS_PER_DAY);
    let (y, m, d) = civil_from_days(days - DAYS_1601_TO_1970);
    let seconds = rest / TICKS_PER_SECOND;
    SYSTEMTIME {
        wYear: y as u16,
        wMonth: m as u16,
        // 1601-01-01 was a Monday.
        wDayOfWeek: ((days + 1) % 7) as u16,
        wDay: d as u16,
        wHour: (seconds / 3600) as u16,
        wMinute: (seconds / 60 % 60) as u16,
        wSecond: (seconds % 60) as u16,
        wMilliseconds: (rest % TICKS_PER_SECOND / 10_000) as u16,
    }
}

/// FILETIME ticks from a SYSTEMTIME, `None` for an invalid one (before 1601,
/// a day the month lacks, an hour past 23...).
pub(crate) fn from_system_time(t: &SYSTEMTIME) -> Option<i64> {
    if !(1601..=30827).contains(&t.wYear)
        || !(1..=12).contains(&t.wMonth)
        || t.wDay == 0
        || t.wDay > days_in_month(t.wYear, t.wMonth)
        || t.wHour > 23
        || t.wMinute > 59
        || t.wSecond > 59
        || t.wMilliseconds > 999
    {
        return None;
    }
    let days = days_from_civil(i64::from(t.wYear), u32::from(t.wMonth), u32::from(t.wDay)) + DAYS_1601_TO_1970;
    let seconds = i64::from(t.wHour) * 3600 + i64::from(t.wMinute) * 60 + i64::from(t.wSecond);
    Some(days * TICKS_PER_DAY + seconds * TICKS_PER_SECOND + i64::from(t.wMilliseconds) * 10_000)
}

/// Now, as FILETIME ticks (UTC).
pub(crate) fn now_ticks() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a clock read into a local.
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) };
    (ts.tv_sec + EPOCH_SECONDS) * TICKS_PER_SECOND + ts.tv_nsec / 100
}

/// libc's view of a Unix time in the local zone.
pub(crate) fn local_tm(unix: i64) -> libc::tm {
    // SAFETY: `localtime_r` fills the structure it is given.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&unix, &mut tm);
        tm
    }
}

/// Seconds east of UTC at the Unix time `unix`.
pub(crate) fn offset_at(unix: i64) -> i64 {
    local_tm(unix).tm_gmtoff
}

fn unix_of(ticks: i64) -> i64 {
    ticks.div_euclid(TICKS_PER_SECOND) - EPOCH_SECONDS
}

/// Local time now, as a SYSTEMTIME.
pub(crate) fn local_now() -> SYSTEMTIME {
    let now = now_ticks();
    to_system_time(now + offset_at(unix_of(now)) * TICKS_PER_SECOND)
}

fn read_ft(ft: *const FILETIME) -> i64 {
    // SAFETY: the caller's FILETIME (4-byte aligned in Windows' structures).
    let ft = unsafe { ft.read_unaligned() };
    (u64::from(ft.dwLowDateTime) | u64::from(ft.dwHighDateTime) << 32) as i64
}

fn write_ft(out: *mut FILETIME, ticks: i64) {
    let t = ticks as u64;
    // SAFETY: the caller's FILETIME.
    unsafe { put(out, FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 }) };
}

win32! {
    fn GetLocalTime(out: *mut SYSTEMTIME) {
        // SAFETY: the caller's SYSTEMTIME.
        unsafe { put(out, local_now()) };
    }
}

pub(crate) extern "win64" fn GetSystemTime(out: *mut SYSTEMTIME) {
    // SAFETY: the caller's SYSTEMTIME.
    unsafe { put(out, to_system_time(now_ticks())) };
}

pub(crate) extern "win64" fn FileTimeToSystemTime(ft: *const FILETIME, out: *mut SYSTEMTIME) -> i32 {
    if ft.is_null() || out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let ticks = read_ft(ft);
    if ticks < 0 {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the caller's SYSTEMTIME.
    unsafe { put(out, to_system_time(ticks)) };
    1
}

pub(crate) extern "win64" fn SystemTimeToFileTime(st: *const SYSTEMTIME, out: *mut FILETIME) -> i32 {
    if st.is_null() || out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the caller's SYSTEMTIME.
    match from_system_time(&unsafe { st.read_unaligned() }) {
        Some(ticks) => {
            write_ft(out, ticks);
            1
        }
        None => fail(ERROR_INVALID_PARAMETER, 0),
    }
}

pub(crate) extern "win64" fn FileTimeToLocalFileTime(ft: *const FILETIME, out: *mut FILETIME) -> i32 {
    if ft.is_null() || out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    write_ft(out, read_ft(ft) + offset_at(unix_of(now_ticks())) * TICKS_PER_SECOND);
    1
}

pub(crate) extern "win64" fn LocalFileTimeToFileTime(ft: *const FILETIME, out: *mut FILETIME) -> i32 {
    if ft.is_null() || out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    write_ft(out, read_ft(ft) - offset_at(unix_of(now_ticks())) * TICKS_PER_SECOND);
    1
}

/// This year's change of offset nearest after `from` (Unix seconds), to the
/// second, within `days`: the first second with the new offset.
fn next_change(from: i64, days: i64) -> Option<i64> {
    let start = offset_at(from);
    let mut lo = from;
    let mut step_found = None;
    for d in 1..=days {
        let t = from + d * 86_400;
        if offset_at(t) != start {
            step_found = Some(t);
            break;
        }
        lo = t;
    }
    let mut hi = step_found?;
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if offset_at(mid) == start { lo = mid } else { hi = mid }
    }
    Some(hi)
}

/// A transition as Windows' rule: month, weekday, which one (5: the last), local time.
fn rule(unix: i64, offset_before: i64) -> SYSTEMTIME {
    let local = to_system_time((unix + offset_before + EPOCH_SECONDS) * TICKS_PER_SECOND);
    let week = (local.wDay - 1) / 7 + 1;
    let last = local.wDay + 7 > days_in_month(local.wYear, local.wMonth);
    SYSTEMTIME {
        wYear: 0,
        wMonth: local.wMonth,
        wDayOfWeek: local.wDayOfWeek,
        wDay: if last { 5 } else { week },
        wHour: local.wHour,
        wMinute: local.wMinute,
        wSecond: local.wSecond,
        wMilliseconds: 0,
    }
}

fn zone_name(unix: i64) -> [u16; 32] {
    let tm = local_tm(unix);
    let mut out = [0u16; 32];
    if !tm.tm_zone.is_null() {
        // SAFETY: libc's NUL-terminated zone abbreviation.
        let name = unsafe { std::ffi::CStr::from_ptr(tm.tm_zone) }.to_string_lossy().into_owned();
        for (o, u) in out.iter_mut().zip(name.encode_utf16().take(31)) {
            *o = u;
        }
    }
    out
}

/// The zone as Windows describes it, and whether daylight time is in force now.
fn zone() -> (TIME_ZONE_INFORMATION, u32) {
    let now = unix_of(now_ticks());
    let year = to_system_time(now_ticks()).wYear;
    let jan1 = days_from_civil(i64::from(year), 1, 1) * 86_400 + 43_200;
    let first = next_change(jan1, 366);
    let second = first.and_then(|f| next_change(f + 3600, 366 - (f - jan1) / 86_400));
    // SAFETY: a zeroed structure, filled below.
    let mut tz: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    let now_tm = local_tm(now);
    match (first, second) {
        (Some(a), Some(b)) => {
            // Daylight time is the period with the larger offset.
            let (before_a, after_a) = (offset_at(a - 1), offset_at(a));
            let (to_daylight, to_standard) = if after_a > before_a { (a, b) } else { (b, a) };
            let standard = offset_at(to_standard);
            let daylight = offset_at(to_daylight);
            tz.Bias = (-standard / 60) as i32;
            tz.DaylightBias = (-(daylight - standard) / 60) as i32;
            tz.StandardDate = rule(to_standard, daylight);
            tz.DaylightDate = rule(to_daylight, standard);
            tz.StandardName = zone_name(to_standard);
            tz.DaylightName = zone_name(to_daylight);
            (tz, if now_tm.tm_isdst > 0 { 2 } else { 1 })
        }
        _ => {
            tz.Bias = (-now_tm.tm_gmtoff / 60) as i32;
            tz.StandardName = zone_name(now);
            tz.DaylightName = zone_name(now);
            // TIME_ZONE_ID_UNKNOWN: no daylight saving time.
            (tz, 0)
        }
    }
}

pub(crate) extern "win64" fn GetTimeZoneInformation(out: *mut TIME_ZONE_INFORMATION) -> u32 {
    if out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, u32::MAX);
    }
    let (tz, id) = zone();
    // SAFETY: the caller's structure.
    unsafe { put(out, tz) };
    id
}

pub(crate) extern "win64" fn GetDynamicTimeZoneInformation(out: *mut DYNAMIC_TIME_ZONE_INFORMATION) -> u32 {
    if out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, u32::MAX);
    }
    let (tz, id) = zone();
    // SAFETY: a zeroed structure, filled from the plain one.
    let mut d: DYNAMIC_TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    d.Bias = tz.Bias;
    d.StandardName = tz.StandardName;
    d.StandardDate = tz.StandardDate;
    d.StandardBias = tz.StandardBias;
    d.DaylightName = tz.DaylightName;
    d.DaylightDate = tz.DaylightDate;
    d.DaylightBias = tz.DaylightBias;
    let key = std::fs::read_link("/etc/localtime")
        .ok()
        .and_then(|p| p.to_str().and_then(|s| s.split("zoneinfo/").nth(1).map(str::to_owned)))
        .or_else(|| std::env::var("TZ").ok())
        .unwrap_or_default();
    for (o, u) in d.TimeZoneKeyName.iter_mut().zip(key.encode_utf16().take(127)) {
        *o = u;
    }
    // SAFETY: the caller's structure.
    unsafe { put(out, d) };
    id
}

/// shortcut: only the local zone converts (a zone the caller describes
/// itself is not applied): the one every caller passes.
pub(crate) extern "win64" fn SystemTimeToTzSpecificLocalTime(_tz: *const TIME_ZONE_INFORMATION, utc: *const SYSTEMTIME, out: *mut SYSTEMTIME) -> i32 {
    if utc.is_null() || out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the caller's SYSTEMTIME.
    let Some(ticks) = from_system_time(&unsafe { utc.read_unaligned() }) else {
        return fail(ERROR_INVALID_PARAMETER, 0);
    };
    // SAFETY: the caller's out structure.
    unsafe { put(out, to_system_time(ticks + offset_at(unix_of(ticks)) * TICKS_PER_SECOND)) };
    1
}

pub(crate) extern "win64" fn TzSpecificLocalTimeToSystemTime(_tz: *const TIME_ZONE_INFORMATION, local: *const SYSTEMTIME, out: *mut SYSTEMTIME) -> i32 {
    if local.is_null() || out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the caller's SYSTEMTIME.
    let Some(ticks) = from_system_time(&unsafe { local.read_unaligned() }) else {
        return fail(ERROR_INVALID_PARAMETER, 0);
    };
    // The offset at the local time read as UTC, then once more at the UTC guess.
    let guess = ticks - offset_at(unix_of(ticks)) * TICKS_PER_SECOND;
    let utc = ticks - offset_at(unix_of(guess)) * TICKS_PER_SECOND;
    // SAFETY: the caller's out structure.
    unsafe { put(out, to_system_time(utc)) };
    1
}

pub(crate) fn exports(out: &mut Vec<crate::GuestExport>) {
    exports!(out, KERNEL;
        GetLocalTime::win64, GetSystemTime, FileTimeToSystemTime, SystemTimeToFileTime,
        FileTimeToLocalFileTime, LocalFileTimeToFileTime, GetTimeZoneInformation, GetDynamicTimeZoneInformation,
        SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_times_and_system_times_round_trip() {
        let t = SYSTEMTIME { wYear: 2024, wMonth: 2, wDayOfWeek: 0, wDay: 29, wHour: 23, wMinute: 59, wSecond: 58, wMilliseconds: 999 };
        let mut ft = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        assert_eq!(SystemTimeToFileTime(&t, &mut ft), 1);
        let mut back: SYSTEMTIME = unsafe { std::mem::zeroed() };
        assert_eq!(FileTimeToSystemTime(&ft, &mut back), 1);
        assert_eq!((back.wYear, back.wMonth, back.wDay, back.wHour, back.wMinute, back.wSecond, back.wMilliseconds), (2024, 2, 29, 23, 59, 58, 999));
        // 2024-02-29 was a Thursday.
        assert_eq!(back.wDayOfWeek, 4);
        // The Unix epoch.
        let epoch = to_system_time(EPOCH_SECONDS * TICKS_PER_SECOND);
        assert_eq!((epoch.wYear, epoch.wMonth, epoch.wDay, epoch.wDayOfWeek), (1970, 1, 1, 4));
        // Invalid dates are refused.
        let bad = SYSTEMTIME { wDay: 30, ..t };
        assert_eq!(SystemTimeToFileTime(&bad, &mut ft), 0);
        assert_eq!(sunset_linux_core::last_error(), ERROR_INVALID_PARAMETER);
        let early = SYSTEMTIME { wYear: 1600, ..t };
        assert_eq!(SystemTimeToFileTime(&early, &mut ft), 0);
    }

    #[test]
    fn local_time_follows_the_zone_offset() {
        let now = now_ticks();
        let local = local_now();
        let utc = to_system_time(now);
        let offset = offset_at(unix_of(now));
        let back = from_system_time(&local).unwrap() - offset * TICKS_PER_SECOND;
        assert!((back - from_system_time(&utc).unwrap()).abs() < 5 * TICKS_PER_SECOND);
        let mut tz: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
        let id = GetTimeZoneInformation(&mut tz);
        assert!(id <= 2);
        // Bias is UTC minus local, in minutes, standard time's.
        if id == 1 || id == 0 {
            assert_eq!(i64::from(tz.Bias), -offset / 60);
        }
    }

    /// Runs in a process of its own with `TZ=Europe/Paris` from the start, so
    /// no other test sees the zone change.
    #[test]
    fn daylight_rules_come_out_as_windows_writes_them() {
        const CHILD: &str = "SUNSET_TZ_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "time::tests::daylight_rules_come_out_as_windows_writes_them", "--test-threads=1"])
                .env(CHILD, "1")
                .env("TZ", "Europe/Paris")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let (tz, _) = zone();
        if tz.DaylightDate.wMonth == 0 {
            // No zoneinfo on this machine.
            return;
        }
        // Paris: last Sunday of March 02:00 -> 03:00, last Sunday of October 03:00 -> 02:00.
        assert_eq!(tz.Bias, -60);
        assert_eq!(tz.DaylightBias, -60);
        assert_eq!((tz.DaylightDate.wMonth, tz.DaylightDate.wDay, tz.DaylightDate.wDayOfWeek, tz.DaylightDate.wHour), (3, 5, 0, 2));
        assert_eq!((tz.StandardDate.wMonth, tz.StandardDate.wDay, tz.StandardDate.wDayOfWeek, tz.StandardDate.wHour), (10, 5, 0, 3));
    }
}
