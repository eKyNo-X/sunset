//! Locales: the user's locale and languages, locale information, date and
//! time formatting, and `FormatMessage`.
//!
//! The user's locale comes from the environment, as Linux programs take it:
//! `LC_ALL`, then `LC_CTYPE`, then `LANG` (`fr_FR.UTF-8` is `fr-FR`; `C`,
//! `POSIX` or nothing is `en-US`; a language alone takes its main country,
//! `fr` is `fr-FR`). The preferred UI languages are `LANGUAGE`'s list
//! (`fr:en`), then `LC_ALL`, `LC_MESSAGES`, `LANG`. The title picks its
//! language (speech included) from these (`xpackage.rs`, `user_locale`).
//!
//! `GetLocaleInfo*` answers from a table of 40 locales: names, codes,
//! separators, date and time patterns, code pages, first day, measure.
//! shortcut: day and month names, and AM/PM, are English for every locale;
//! a locale outside the table is answered as `en-US` with its own name.
//! `FormatMessage` knows Windows' English text for common errors, and
//! formats `FROM_STRING` messages with `%1`..`%99` inserts (from the macOS
//! port's `host_posix/system.rs`).

use std::ffi::c_void;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Globalization::*;

use crate::strings::copy_out;
use crate::{KERNEL, exports, fail, put, win32};

/// One locale's answers.
pub(crate) struct Locale {
    pub(crate) name: &'static str,
    pub(crate) lcid: u32,
    language: &'static str,
    country: &'static str,
    native: &'static str,
    decimal: &'static str,
    thousand: &'static str,
    short_date: &'static str,
    long_date: &'static str,
    time: &'static str,
    /// Monday 0 .. Sunday 6.
    first_day: u8,
    ansi: u32,
    oem: u32,
    currency: &'static str,
    iso_currency: &'static str,
    /// 0 metric, 1 US.
    measure: u8,
}

const fn l(
    name: &'static str,
    lcid: u32,
    language: &'static str,
    country: &'static str,
    native: &'static str,
    decimal: &'static str,
    thousand: &'static str,
    short_date: &'static str,
    long_date: &'static str,
    time: &'static str,
    first_day: u8,
    ansi: u32,
    currency: &'static str,
    iso_currency: &'static str,
) -> Locale {
    Locale {
        name,
        lcid,
        language,
        country,
        native,
        decimal,
        thousand,
        short_date,
        long_date,
        time,
        first_day,
        ansi,
        oem: if ansi == 1252 { 850 } else { 437 },
        currency,
        iso_currency,
        measure: 0,
    }
}

static LOCALES: [Locale; 40] = [
    Locale { measure: 1, oem: 437, ..l("en-US", 0x0409, "English", "United States", "English (United States)", ".", ",", "M/d/yyyy", "dddd, MMMM d, yyyy", "h:mm:ss tt", 6, 1252, "$", "USD") },
    l("en-GB", 0x0809, "English", "United Kingdom", "English (United Kingdom)", ".", ",", "dd/MM/yyyy", "dd MMMM yyyy", "HH:mm:ss", 0, 1252, "£", "GBP"),
    l("en-CA", 0x1009, "English", "Canada", "English (Canada)", ".", ",", "yyyy-MM-dd", "MMMM d, yyyy", "h:mm:ss tt", 6, 1252, "$", "CAD"),
    l("en-AU", 0x0C09, "English", "Australia", "English (Australia)", ".", ",", "d/MM/yyyy", "dddd, d MMMM yyyy", "h:mm:ss tt", 0, 1252, "$", "AUD"),
    l("en-IE", 0x1809, "English", "Ireland", "English (Ireland)", ".", ",", "dd/MM/yyyy", "dddd d MMMM yyyy", "HH:mm:ss", 0, 1252, "€", "EUR"),
    l("en-NZ", 0x1409, "English", "New Zealand", "English (New Zealand)", ".", ",", "d/MM/yyyy", "dddd, d MMMM yyyy", "h:mm:ss tt", 0, 1252, "$", "NZD"),
    l("fr-FR", 0x040C, "French", "France", "français (France)", ",", "\u{202F}", "dd/MM/yyyy", "dddd d MMMM yyyy", "HH:mm:ss", 0, 1252, "€", "EUR"),
    l("fr-CA", 0x0C0C, "French", "Canada", "français (Canada)", ",", "\u{A0}", "yyyy-MM-dd", "d MMMM yyyy", "HH:mm:ss", 6, 1252, "$", "CAD"),
    l("fr-BE", 0x080C, "French", "Belgium", "français (Belgique)", ",", "\u{202F}", "dd-MM-yy", "dddd d MMMM yyyy", "HH:mm:ss", 0, 1252, "€", "EUR"),
    l("fr-CH", 0x100C, "French", "Switzerland", "français (Suisse)", ".", "\u{202F}", "dd.MM.yyyy", "dddd, d MMMM yyyy", "HH:mm:ss", 0, 1252, "CHF", "CHF"),
    l("de-DE", 0x0407, "German", "Germany", "Deutsch (Deutschland)", ",", ".", "dd.MM.yyyy", "dddd, d. MMMM yyyy", "HH:mm:ss", 0, 1252, "€", "EUR"),
    l("de-AT", 0x0C07, "German", "Austria", "Deutsch (Österreich)", ",", "\u{A0}", "dd.MM.yyyy", "dddd, d. MMMM yyyy", "HH:mm:ss", 0, 1252, "€", "EUR"),
    l("de-CH", 0x0807, "German", "Switzerland", "Deutsch (Schweiz)", ".", "’", "dd.MM.yyyy", "dddd, d. MMMM yyyy", "HH:mm:ss", 0, 1252, "CHF", "CHF"),
    l("es-ES", 0x0C0A, "Spanish", "Spain", "español (España)", ",", ".", "dd/MM/yyyy", "dddd, d' de 'MMMM' de 'yyyy", "H:mm:ss", 0, 1252, "€", "EUR"),
    l("es-MX", 0x080A, "Spanish", "Mexico", "español (México)", ".", ",", "dd/MM/yyyy", "dddd, d' de 'MMMM' de 'yyyy", "hh:mm:ss tt", 6, 1252, "$", "MXN"),
    l("es-AR", 0x2C0A, "Spanish", "Argentina", "español (Argentina)", ",", ".", "d/M/yyyy", "dddd, d' de 'MMMM' de 'yyyy", "HH:mm:ss", 0, 1252, "$", "ARS"),
    l("it-IT", 0x0410, "Italian", "Italy", "italiano (Italia)", ",", ".", "dd/MM/yyyy", "dddd d MMMM yyyy", "HH:mm:ss", 0, 1252, "€", "EUR"),
    l("pt-BR", 0x0416, "Portuguese", "Brazil", "português (Brasil)", ",", ".", "dd/MM/yyyy", "dddd, d' de 'MMMM' de 'yyyy", "HH:mm:ss", 6, 1252, "R$", "BRL"),
    l("pt-PT", 0x0816, "Portuguese", "Portugal", "português (Portugal)", ",", "\u{A0}", "dd/MM/yyyy", "dddd, d' de 'MMMM' de 'yyyy", "HH:mm:ss", 6, 1252, "€", "EUR"),
    l("nl-NL", 0x0413, "Dutch", "Netherlands", "Nederlands (Nederland)", ",", ".", "d-M-yyyy", "dddd d MMMM yyyy", "HH:mm:ss", 0, 1252, "€", "EUR"),
    l("nl-BE", 0x0813, "Dutch", "Belgium", "Nederlands (België)", ",", ".", "d/MM/yyyy", "dddd d MMMM yyyy", "HH:mm:ss", 0, 1252, "€", "EUR"),
    l("sv-SE", 0x041D, "Swedish", "Sweden", "svenska (Sverige)", ",", "\u{A0}", "yyyy-MM-dd", "'den 'd MMMM yyyy", "HH:mm:ss", 0, 1252, "kr", "SEK"),
    l("da-DK", 0x0406, "Danish", "Denmark", "dansk (Danmark)", ",", ".", "dd-MM-yyyy", "d. MMMM yyyy", "HH:mm:ss", 0, 1252, "kr.", "DKK"),
    l("nb-NO", 0x0414, "Norwegian Bokmål", "Norway", "norsk bokmål (Norge)", ",", "\u{A0}", "dd.MM.yyyy", "d. MMMM yyyy", "HH:mm:ss", 0, 1252, "kr", "NOK"),
    l("fi-FI", 0x040B, "Finnish", "Finland", "suomi (Suomi)", ",", "\u{A0}", "d.M.yyyy", "dddd d. MMMM yyyy", "H:mm:ss", 0, 1252, "€", "EUR"),
    l("pl-PL", 0x0415, "Polish", "Poland", "polski (Polska)", ",", "\u{A0}", "dd.MM.yyyy", "dddd, d MMMM yyyy", "HH:mm:ss", 0, 1250, "zł", "PLN"),
    l("cs-CZ", 0x0405, "Czech", "Czechia", "čeština (Česko)", ",", "\u{A0}", "dd.MM.yyyy", "dddd d. MMMM yyyy", "H:mm:ss", 0, 1250, "Kč", "CZK"),
    l("hu-HU", 0x040E, "Hungarian", "Hungary", "magyar (Magyarország)", ",", "\u{A0}", "yyyy. MM. dd.", "yyyy. MMMM d., dddd", "H:mm:ss", 0, 1250, "Ft", "HUF"),
    l("ro-RO", 0x0418, "Romanian", "Romania", "română (România)", ",", ".", "dd.MM.yyyy", "dddd, d MMMM yyyy", "HH:mm:ss", 0, 1250, "RON", "RON"),
    l("ru-RU", 0x0419, "Russian", "Russia", "русский (Россия)", ",", "\u{A0}", "dd.MM.yyyy", "d MMMM yyyy 'г.'", "H:mm:ss", 0, 1251, "₽", "RUB"),
    l("uk-UA", 0x0422, "Ukrainian", "Ukraine", "українська (Україна)", ",", "\u{A0}", "dd.MM.yyyy", "d MMMM yyyy 'р.'", "H:mm:ss", 0, 1251, "₴", "UAH"),
    l("tr-TR", 0x041F, "Turkish", "Türkiye", "Türkçe (Türkiye)", ",", ".", "d.MM.yyyy", "d MMMM yyyy dddd", "HH:mm:ss", 0, 1254, "₺", "TRY"),
    l("el-GR", 0x0408, "Greek", "Greece", "Ελληνικά (Ελλάδα)", ",", ".", "d/M/yyyy", "dddd, d MMMM yyyy", "h:mm:ss tt", 0, 1253, "€", "EUR"),
    l("he-IL", 0x040D, "Hebrew", "Israel", "עברית (ישראל)", ".", ",", "dd/MM/yyyy", "dddd dd MMMM yyyy", "HH:mm:ss", 6, 1255, "₪", "ILS"),
    l("ar-SA", 0x0401, "Arabic", "Saudi Arabia", "العربية (المملكة العربية السعودية)", ".", ",", "dd/MM/yy", "dd/MMMM/yyyy", "hh:mm:ss tt", 6, 1256, "ر.س.\u{200F}", "SAR"),
    l("th-TH", 0x041E, "Thai", "Thailand", "ไทย (ไทย)", ".", ",", "d/M/yyyy", "dddd'ที่ 'd MMMM g yyyy", "H:mm:ss", 0, 874, "฿", "THB"),
    l("ja-JP", 0x0411, "Japanese", "Japan", "日本語 (日本)", ".", ",", "yyyy/MM/dd", "yyyy'年'M'月'd'日'", "H:mm:ss", 6, 932, "¥", "JPY"),
    l("ko-KR", 0x0412, "Korean", "Korea", "한국어 (대한민국)", ".", ",", "yyyy-MM-dd", "yyyy'년' M'월' d'일' dddd", "tt h:mm:ss", 6, 949, "₩", "KRW"),
    l("zh-CN", 0x0804, "Chinese", "China", "中文(中国)", ".", ",", "yyyy/M/d", "yyyy'年'M'月'd'日'", "H:mm:ss", 0, 936, "¥", "CNY"),
    l("zh-TW", 0x0404, "Chinese", "Taiwan", "中文(台灣)", ".", ",", "yyyy/M/d", "yyyy'年'M'月'd'日'", "tt hh:mm:ss", 6, 950, "$", "TWD"),
];

/// The locale of `name` (case does not matter), if the table has it.
pub(crate) fn by_name(name: &str) -> Option<&'static Locale> {
    LOCALES.iter().find(|l| l.name.eq_ignore_ascii_case(name))
}

fn by_lcid(lcid: u32) -> Option<&'static Locale> {
    match lcid {
        // LOCALE_USER_DEFAULT, LOCALE_SYSTEM_DEFAULT, LOCALE_CUSTOM_*: the user's.
        0x0400 | 0x0800 | 0x0C00 | 0x1000 | 0 => Some(user()),
        _ => LOCALES.iter().find(|l| l.lcid == lcid),
    }
}

/// A POSIX locale (`fr_FR.UTF-8@euro`) as a Windows name (`fr-FR`).
pub(crate) fn from_posix(value: &str) -> Option<String> {
    let base = value.split(['.', '@']).next()?.trim();
    if base.is_empty() || base == "C" || base == "POSIX" {
        return None;
    }
    let mut parts = base.split(['_', '-']);
    let lang = parts.next()?.to_ascii_lowercase();
    if lang.len() < 2 || !lang.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    match parts.next() {
        Some(country) if !country.is_empty() => Some(format!("{lang}-{}", country.to_ascii_uppercase())),
        // A language alone: its first locale in the table.
        _ => Some(LOCALES.iter().find(|l| l.name.starts_with(&format!("{lang}-"))).map_or_else(|| lang.clone(), |l| l.name.to_owned())),
    }
}

fn env_locale(keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()).and_then(|v| from_posix(&v)))
}

/// The user's locale name (`en-US` when the environment names none).
pub(crate) fn user_name() -> String {
    env_locale(&["LC_ALL", "LC_CTYPE", "LANG"]).unwrap_or_else(|| "en-US".to_owned())
}

/// The user's locale, `en-US` for one outside the table.
pub(crate) fn user() -> &'static Locale {
    by_name(&user_name()).unwrap_or(&LOCALES[0])
}

/// The preferred UI languages, most wanted first.
pub(crate) fn ui_languages() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Ok(list) = std::env::var("LANGUAGE") {
        out.extend(list.split(':').filter_map(from_posix));
    }
    if let Some(l) = env_locale(&["LC_ALL", "LC_MESSAGES", "LANG"]) {
        out.push(l);
    }
    if out.is_empty() {
        out.push("en-US".to_owned());
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|l| seen.insert(l.to_ascii_lowercase()));
    out
}

pub(crate) fn write_wide(text: &str, out: *mut u16, size: i32) -> i32 {
    let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
    copy_out(&units, out, size)
}

win32! {
    fn GetUserDefaultLocaleName(out: *mut u16, size: i32) -> i32 {
        write_wide(&user_name(), out, size)
    }

    fn GetUserPreferredUILanguages(flags: u32, count: *mut u32, out: *mut u16, size: *mut u32) -> i32 {
        // SAFETY: the caller's in-out size.
        unsafe { ui_language_list(flags, count, out, size) }
    }
}

/// A MUI language list (names or hexadecimal ids), NUL-separated and
/// ending in an extra NUL, sized first when `out` is null.
unsafe fn ui_language_list(flags: u32, count: *mut u32, out: *mut u16, size: *mut u32) -> i32 {
    if size.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let langs = ui_languages();
    let mut units: Vec<u16> = Vec::new();
    for l in &langs {
        let text = if flags & MUI_LANGUAGE_ID != 0 { format!("{:04X}", by_name(l).map_or(0x0409, |x| x.lcid)) } else { l.clone() };
        units.extend(text.encode_utf16());
        units.push(0);
    }
    units.push(0);
    // SAFETY: the caller's out pointers.
    unsafe {
        put(count, langs.len() as u32);
        let room = size.read();
        size.write(units.len() as u32);
        if out.is_null() {
            return 1;
        }
        if (room as usize) < units.len() {
            return fail(ERROR_INSUFFICIENT_BUFFER, 0);
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), out, units.len());
    }
    1
}

pub(crate) extern "win64" fn GetSystemPreferredUILanguages(flags: u32, count: *mut u32, out: *mut u16, size: *mut u32) -> i32 {
    // SAFETY: as GetUserPreferredUILanguages.
    unsafe { ui_language_list(flags, count, out, size) }
}

pub(crate) extern "win64" fn GetThreadPreferredUILanguages(flags: u32, count: *mut u32, out: *mut u16, size: *mut u32) -> i32 {
    // SAFETY: as GetUserPreferredUILanguages.
    unsafe { ui_language_list(flags, count, out, size) }
}

pub(crate) extern "win64" fn GetUserDefaultLocaleNameW64(out: *mut u16, size: i32) -> i32 {
    write_wide(&user_name(), out, size)
}

pub(crate) extern "win64" fn GetSystemDefaultLocaleName(out: *mut u16, size: i32) -> i32 {
    write_wide(&user_name(), out, size)
}

pub(crate) extern "win64" fn GetUserDefaultLCID() -> u32 {
    user().lcid
}

pub(crate) extern "win64" fn GetSystemDefaultLCID() -> u32 {
    user().lcid
}

pub(crate) extern "win64" fn GetThreadLocale() -> u32 {
    user().lcid
}

pub(crate) extern "win64" fn GetUserDefaultLangID() -> u16 {
    user().lcid as u16
}

pub(crate) extern "win64" fn GetSystemDefaultLangID() -> u16 {
    user().lcid as u16
}

pub(crate) extern "win64" fn GetUserDefaultUILanguage() -> u16 {
    ui_languages().first().and_then(|l| by_name(l)).map_or(0x0409, |l| l.lcid as u16)
}

pub(crate) extern "win64" fn GetSystemDefaultUILanguage() -> u16 {
    GetUserDefaultUILanguage()
}

pub(crate) extern "win64" fn GetUserDefaultGeoName(out: *mut u16, size: i32) -> i32 {
    let name = user_name();
    write_wide(name.split('-').nth(1).unwrap_or("US"), out, size)
}

pub(crate) extern "win64" fn GetUserGeoID(_class: u32) -> i32 {
    // GEOID of the United States; a title that maps it uses the name call above.
    244
}

pub(crate) extern "win64" fn LocaleNameToLCID(name: *const u16, _flags: u32) -> u32 {
    // SAFETY: the caller's name (null is the user's locale).
    let Some(name) = (unsafe { crate::wide_string(name) }) else { return user().lcid };
    if name.is_empty() || name == "!x-sys-default-locale" {
        return user().lcid;
    }
    by_name(&name).map_or_else(|| fail(ERROR_INVALID_PARAMETER, 0), |l| l.lcid)
}

pub(crate) extern "win64" fn LCIDToLocaleName(lcid: u32, out: *mut u16, size: i32, _flags: u32) -> i32 {
    match by_lcid(lcid) {
        Some(l) => write_wide(l.name, out, size),
        None => fail(ERROR_INVALID_PARAMETER, 0),
    }
}

pub(crate) extern "win64" fn IsValidLocaleName(name: *const u16) -> i32 {
    // SAFETY: the caller's name.
    i32::from(unsafe { crate::wide_string(name) }.is_some_and(|n| by_name(&n).is_some()))
}

pub(crate) extern "win64" fn IsValidLocale(lcid: u32, _flags: u32) -> i32 {
    i32::from(by_lcid(lcid).is_some())
}

pub(crate) extern "win64" fn ResolveLocaleName(name: *const u16, out: *mut u16, size: i32) -> i32 {
    // SAFETY: the caller's name.
    let asked = unsafe { crate::wide_string(name) }.unwrap_or_else(user_name);
    let found = by_name(&asked).map(|l| l.name).or_else(|| {
        let lang = asked.split('-').next().unwrap_or("");
        LOCALES.iter().find(|l| l.name.split('-').next() == Some(lang)).map(|l| l.name)
    });
    match found {
        Some(n) => write_wide(n, out, size),
        None => fail(ERROR_INVALID_PARAMETER, 0),
    }
}

const DAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// One locale datum as text, or a number for `LOCALE_RETURN_NUMBER`.
enum Info {
    Text(String),
    Number(u32),
}

fn info(l: &Locale, name: &str, kind: u32) -> Option<Info> {
    use Info::*;
    let (lang, country) = name.split_once('-').unwrap_or((name, ""));
    let t = |s: &str| Some(Text(s.to_owned()));
    let short_time = l.time.replace(":ss", "");
    Some(match kind {
        LOCALE_SNAME => Text(name.to_owned()),
        LOCALE_ILANGUAGE => Text(format!("{:04x}", l.lcid & 0xFFFF)),
        LOCALE_SISO639LANGNAME | LOCALE_SPARENT => Text(lang.to_owned()),
        LOCALE_SISO639LANGNAME2 => Text(lang.to_owned()),
        LOCALE_SISO3166CTRYNAME | LOCALE_SISO3166CTRYNAME2 => Text(country.to_owned()),
        LOCALE_SENGLISHLANGUAGENAME => Text(l.language.to_owned()),
        LOCALE_SENGLISHCOUNTRYNAME => Text(l.country.to_owned()),
        LOCALE_SENGLISHDISPLAYNAME => Text(format!("{} ({})", l.language, l.country)),
        LOCALE_SLOCALIZEDDISPLAYNAME | LOCALE_SNATIVEDISPLAYNAME => Text(l.native.to_owned()),
        LOCALE_SNATIVELANGUAGENAME => Text(l.native.split(" (").next().unwrap_or(l.native).to_owned()),
        LOCALE_SNATIVECOUNTRYNAME => Text(l.native.split(" (").nth(1).map_or(l.country, |c| c.trim_end_matches(')')).to_owned()),
        LOCALE_SDECIMAL | LOCALE_SMONDECIMALSEP => Text(l.decimal.to_owned()),
        LOCALE_STHOUSAND | LOCALE_SMONTHOUSANDSEP => Text(l.thousand.to_owned()),
        LOCALE_SGROUPING | LOCALE_SMONGROUPING => return t("3;0"),
        LOCALE_SLIST => return t(if l.decimal == "," { ";" } else { "," }),
        LOCALE_IMEASURE => Number(u32::from(l.measure)),
        LOCALE_IDIGITS | LOCALE_ICURRDIGITS => Number(2),
        LOCALE_ILZERO => Number(1),
        LOCALE_INEGNUMBER => Number(1),
        LOCALE_SNATIVEDIGITS => return t("0123456789"),
        LOCALE_SCURRENCY => Text(l.currency.to_owned()),
        LOCALE_SINTLSYMBOL => Text(l.iso_currency.to_owned()),
        LOCALE_SPOSITIVESIGN => return t(""),
        LOCALE_SNEGATIVESIGN => return t("-"),
        LOCALE_SSHORTDATE => Text(l.short_date.to_owned()),
        LOCALE_SLONGDATE => Text(l.long_date.to_owned()),
        LOCALE_STIMEFORMAT => Text(l.time.to_owned()),
        LOCALE_SSHORTTIME => Text(short_time),
        LOCALE_SYEARMONTH => return t("MMMM yyyy"),
        LOCALE_SDATE => Text(l.short_date.chars().find(|c| !c.is_alphanumeric()).unwrap_or('/').to_string()),
        LOCALE_STIME => return t(":"),
        LOCALE_IDATE => Number(match l.short_date.chars().next() {
            Some('M') => 0,
            Some('d') => 1,
            _ => 2,
        }),
        LOCALE_ITIME => Number(u32::from(!l.time.contains('t'))),
        LOCALE_S1159 => return t("AM"),
        LOCALE_S2359 => return t("PM"),
        LOCALE_IFIRSTDAYOFWEEK => Number(u32::from(l.first_day)),
        LOCALE_IFIRSTWEEKOFYEAR => Number(0),
        LOCALE_IDEFAULTANSICODEPAGE => Number(l.ansi),
        LOCALE_IDEFAULTCODEPAGE => Number(l.oem),
        LOCALE_IDEFAULTMACCODEPAGE => Number(10000),
        LOCALE_IPAPERSIZE => Number(if l.measure == 1 { 1 } else { 9 }),
        LOCALE_ICALENDARTYPE => Number(1),
        LOCALE_IREADINGLAYOUT => Number(u32::from(lang == "ar" || lang == "he")),
        LOCALE_SSCRIPTS => return t("Latn;"),
        k @ LOCALE_SDAYNAME1..=LOCALE_SDAYNAME7 => Text(DAYS[(k - LOCALE_SDAYNAME1) as usize].to_owned()),
        k @ LOCALE_SABBREVDAYNAME1..=LOCALE_SABBREVDAYNAME7 => Text(DAYS[(k - LOCALE_SABBREVDAYNAME1) as usize][..3].to_owned()),
        k @ LOCALE_SMONTHNAME1..=LOCALE_SMONTHNAME12 => Text(MONTHS[(k - LOCALE_SMONTHNAME1) as usize].to_owned()),
        k @ LOCALE_SABBREVMONTHNAME1..=LOCALE_SABBREVMONTHNAME12 => Text(MONTHS[(k - LOCALE_SABBREVMONTHNAME1) as usize][..3].to_owned()),
        LOCALE_SMONTHNAME13 | LOCALE_SABBREVMONTHNAME13 => return t(""),
        _ => return None,
    })
}

fn locale_info(l: &Locale, name: &str, kind: u32, out: *mut u16, size: i32) -> i32 {
    let base = kind & !(LOCALE_RETURN_NUMBER | LOCALE_NOUSEROVERRIDE | LOCALE_USE_CP_ACP | LOCALE_RETURN_GENITIVE_NAMES);
    let Some(answer) = info(l, name, base) else {
        return fail(ERROR_INVALID_FLAGS, 0);
    };
    if kind & LOCALE_RETURN_NUMBER != 0 {
        let n = match answer {
            Info::Number(n) => n,
            Info::Text(s) => match u32::from_str_radix(&s, 16).ok().filter(|_| base == LOCALE_ILANGUAGE).or_else(|| s.parse().ok()) {
                Some(n) => n,
                None => return fail(ERROR_INVALID_FLAGS, 0),
            },
        };
        // Two UTF-16 units hold the number.
        if size == 0 {
            return 2;
        }
        if size < 2 || out.is_null() {
            return fail(ERROR_INSUFFICIENT_BUFFER, 0);
        }
        // SAFETY: the caller's buffer of at least two units.
        unsafe { out.cast::<u32>().write_unaligned(n) };
        return 2;
    }
    let text = match answer {
        Info::Number(n) => n.to_string(),
        Info::Text(s) => s,
    };
    write_wide(&text, out, size)
}

pub(crate) extern "win64" fn GetLocaleInfoEx(name: *const u16, kind: u32, out: *mut u16, size: i32) -> i32 {
    // SAFETY: the caller's name (null: the user's locale).
    let asked = unsafe { crate::wide_string(name) }.filter(|n| !n.is_empty() && n != "!x-sys-default-locale").unwrap_or_else(user_name);
    match by_name(&asked) {
        Some(l) => locale_info(l, l.name, kind, out, size),
        None if asked.contains('-') => locale_info(&LOCALES[0], &asked, kind, out, size),
        None => fail(ERROR_INVALID_PARAMETER, 0),
    }
}

pub(crate) extern "win64" fn GetLocaleInfoW(lcid: u32, kind: u32, out: *mut u16, size: i32) -> i32 {
    match by_lcid(lcid) {
        Some(l) => locale_info(l, l.name, kind, out, size),
        None => fail(ERROR_INVALID_PARAMETER, 0),
    }
}

pub(crate) extern "win64" fn GetLocaleInfoA(lcid: u32, kind: u32, out: *mut u8, size: i32) -> i32 {
    let Some(l) = by_lcid(lcid) else { return fail(ERROR_INVALID_PARAMETER, 0) };
    let mut wide = vec![0u16; 128];
    let n = locale_info(l, l.name, kind, wide.as_mut_ptr(), wide.len() as i32);
    if n == 0 {
        return 0;
    }
    if kind & LOCALE_RETURN_NUMBER != 0 {
        let bytes: Vec<u8> = wide[..2].iter().flat_map(|u| u.to_le_bytes()).collect();
        return copy_out(&bytes, out, size.min(4).max(if size == 0 { 0 } else { 4 }));
    }
    let text = String::from_utf16_lossy(&wide[..n as usize - 1]);
    let mut bytes = text.into_bytes();
    bytes.push(0);
    copy_out(&bytes, out, size)
}

// Dates and times.

/// A picture string (`dddd, MMMM d, yyyy`, `HH:mm:ss tt`) filled from a
/// SYSTEMTIME, with `'quoted'` text kept as it is.
pub(crate) fn picture(format: &str, t: &SYSTEMTIME) -> String {
    let chars: Vec<char> = format.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            i += 1;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        out.push('\'');
                        i += 2;
                        continue;
                    }
                    break;
                }
                out.push(chars[i]);
                i += 1;
            }
            i += 1;
            continue;
        }
        let run = chars[i..].iter().take_while(|&&x| x == c).count();
        i += run;
        let day = (usize::from(t.wDayOfWeek) + 6) % 7;
        let hour12 = match t.wHour % 12 {
            0 => 12,
            h => h,
        };
        match (c, run) {
            ('d', 1) => out.push_str(&t.wDay.to_string()),
            ('d', 2) => out.push_str(&format!("{:02}", t.wDay)),
            ('d', 3) => out.push_str(&DAYS[day][..3]),
            ('d', _) => out.push_str(DAYS[day]),
            ('M', 1) => out.push_str(&t.wMonth.to_string()),
            ('M', 2) => out.push_str(&format!("{:02}", t.wMonth)),
            ('M', 3) => out.push_str(&MONTHS[usize::from(t.wMonth.clamp(1, 12)) - 1][..3]),
            ('M', _) => out.push_str(MONTHS[usize::from(t.wMonth.clamp(1, 12)) - 1]),
            ('y', 1) => out.push_str(&(t.wYear % 100).to_string()),
            ('y', 2) => out.push_str(&format!("{:02}", t.wYear % 100)),
            ('y', _) => out.push_str(&format!("{:04}", t.wYear)),
            ('g', _) => out.push_str("A.D."),
            ('h', 1) => out.push_str(&hour12.to_string()),
            ('h', _) => out.push_str(&format!("{hour12:02}")),
            ('H', 1) => out.push_str(&t.wHour.to_string()),
            ('H', _) => out.push_str(&format!("{:02}", t.wHour)),
            ('m', 1) => out.push_str(&t.wMinute.to_string()),
            ('m', _) => out.push_str(&format!("{:02}", t.wMinute)),
            ('s', 1) => out.push_str(&t.wSecond.to_string()),
            ('s', _) => out.push_str(&format!("{:02}", t.wSecond)),
            ('t', 1) => out.push(if t.wHour < 12 { 'A' } else { 'P' }),
            ('t', _) => out.push_str(if t.wHour < 12 { "AM" } else { "PM" }),
            (c, n) => out.extend(std::iter::repeat_n(c, n)),
        }
    }
    out
}

fn system_time_or_now(time: *const SYSTEMTIME) -> SYSTEMTIME {
    if time.is_null() {
        crate::time::local_now()
    } else {
        // SAFETY: the caller's SYSTEMTIME.
        unsafe { time.read_unaligned() }
    }
}

fn date_format(l: &Locale, flags: u32, time: *const SYSTEMTIME, format: Option<String>, out: *mut u16, size: i32) -> i32 {
    let t = system_time_or_now(time);
    let pattern = format.unwrap_or_else(|| {
        if flags & DATE_LONGDATE != 0 {
            l.long_date.to_owned()
        } else if flags & DATE_YEARMONTH != 0 {
            "MMMM yyyy".to_owned()
        } else if flags & DATE_MONTHDAY != 0 {
            "MMMM d".to_owned()
        } else {
            l.short_date.to_owned()
        }
    });
    write_wide(&picture(&pattern, &t), out, size)
}

fn time_format(l: &Locale, flags: u32, time: *const SYSTEMTIME, format: Option<String>, out: *mut u16, size: i32) -> i32 {
    let t = system_time_or_now(time);
    let mut pattern = format.unwrap_or_else(|| l.time.to_owned());
    if flags & TIME_FORCE24HOURFORMAT != 0 {
        pattern = pattern.replace('h', "H").replace(" tt", "").replace("tt ", "").replace("tt", "");
    }
    if flags & TIME_NOTIMEMARKER != 0 {
        pattern = pattern.replace(" tt", "").replace("tt ", "").replace("tt", "").replace('t', "");
    }
    if flags & TIME_NOMINUTESORSECONDS != 0 {
        pattern = pattern.replace(":mm", "").replace(":ss", "");
    } else if flags & TIME_NOSECONDS != 0 {
        pattern = pattern.replace(":ss", "");
    }
    write_wide(&picture(&pattern, &t), out, size)
}

unsafe fn locale_of_name(name: *const u16) -> &'static Locale {
    // SAFETY: the caller's name.
    unsafe { crate::wide_string(name) }.and_then(|n| by_name(&n)).unwrap_or_else(user)
}

pub(crate) extern "win64" fn GetDateFormatEx(
    locale: *const u16,
    flags: u32,
    time: *const SYSTEMTIME,
    format: *const u16,
    out: *mut u16,
    size: i32,
    _calendar: *const u16,
) -> i32 {
    // SAFETY: the caller's strings.
    unsafe { date_format(locale_of_name(locale), flags, time, crate::wide_string(format), out, size) }
}

pub(crate) extern "win64" fn GetTimeFormatEx(locale: *const u16, flags: u32, time: *const SYSTEMTIME, format: *const u16, out: *mut u16, size: i32) -> i32 {
    // SAFETY: the caller's strings.
    unsafe { time_format(locale_of_name(locale), flags, time, crate::wide_string(format), out, size) }
}

pub(crate) extern "win64" fn GetDateFormatW(lcid: u32, flags: u32, time: *const SYSTEMTIME, format: *const u16, out: *mut u16, size: i32) -> i32 {
    // SAFETY: the caller's format.
    unsafe { date_format(by_lcid(lcid).unwrap_or_else(user), flags, time, crate::wide_string(format), out, size) }
}

pub(crate) extern "win64" fn GetTimeFormatW(lcid: u32, flags: u32, time: *const SYSTEMTIME, format: *const u16, out: *mut u16, size: i32) -> i32 {
    // SAFETY: the caller's format.
    unsafe { time_format(by_lcid(lcid).unwrap_or_else(user), flags, time, crate::wide_string(format), out, size) }
}

// FormatMessage.

/// `FROM_SYSTEM`'s text for `id` (a Win32 error or its `HRESULT`), ending in
/// "\r\n" as Windows' do; "Error 0x%08X" for an id it has no text for
/// (Windows fails with `ERROR_MR_MID_NOT_FOUND`; a log is better served by the number).
pub(crate) fn system_message(id: u32) -> String {
    let code = if id & 0xFFFF_0000 == 0x8007_0000 { id & 0xFFFF } else { id };
    let text = match code {
        0 => "The operation completed successfully.",
        1 => "Incorrect function.",
        2 => "The system cannot find the file specified.",
        3 => "The system cannot find the path specified.",
        4 => "The system cannot open the file.",
        5 => "Access is denied.",
        6 => "The handle is invalid.",
        8 => "Not enough memory resources are available to process this command.",
        14 => "Not enough memory resources are available to complete this operation.",
        18 => "There are no more files.",
        32 => "The process cannot access the file because it is being used by another process.",
        38 => "Reached the end of the file.",
        50 => "The request is not supported.",
        80 => "The file exists.",
        87 => "The parameter is incorrect.",
        109 => "The pipe has been ended.",
        112 => "There is not enough space on the disk.",
        120 => "This function is not supported on this system.",
        122 => "The data area passed to a system call is too small.",
        123 => "The filename, directory name, or volume label syntax is incorrect.",
        145 => "The directory is not empty.",
        183 => "Cannot create a file when that file already exists.",
        232 => "The pipe is being closed.",
        997 => "Overlapped I/O operation is in progress.",
        1168 => "Element not found.",
        0x8000_4001 => "Not implemented",
        0x8000_4002 => "No such interface supported",
        0x8000_4003 => "Invalid pointer",
        0x8000_4005 => "Unspecified error",
        0x8007_000E => "Not enough memory resources are available to complete this operation.",
        _ => return format!("Error 0x{id:08X}\r\n"),
    };
    format!("{text}\r\n")
}

/// Expands a `FROM_STRING` message: `%1`..`%99` with an optional `!printf!`
/// of `s`, `ls`, `ws`, `S`, `d`, `i`, `u`, `x` or `X` (`!s!` when absent), and
/// the escapes `%0` (ends the text), `%n`, `%t`, `%%`, `%.`, `%!` and `% `.
/// Arguments are 64-bit slots; `None` keeps the inserts (`IGNORE_INSERTS`).
/// `narrow` reads `%s` as a narrow string (`FormatMessageA`).
fn expand(format: &str, args: Option<*const u64>, narrow: bool) -> Option<String> {
    let chars: Vec<char> = format.chars().collect();
    let mut text = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        if c != '%' {
            text.push(c);
            continue;
        }
        let Some(&next) = chars.get(i) else {
            text.push('%');
            break;
        };
        i += 1;
        match next {
            '0' => return Some(text),
            'n' => text.push_str("\r\n"),
            't' => text.push('\t'),
            '1'..='9' => {
                let start = i - 2;
                let mut n = next as usize - '0' as usize;
                if let Some(d) = chars.get(i).and_then(|c| c.to_digit(10)) {
                    n = n * 10 + d as usize;
                    i += 1;
                }
                let mut spec = String::from("s");
                if chars.get(i) == Some(&'!') {
                    let end = chars[i + 1..].iter().position(|&c| c == '!')? + i + 1;
                    spec = chars[i + 1..end].iter().collect();
                    i = end + 1;
                }
                let Some(args) = args else {
                    text.extend(&chars[start..i]);
                    continue;
                };
                if args.is_null() {
                    return None;
                }
                // SAFETY: the caller passes an argument for each insert it uses.
                let arg = unsafe { args.add(n - 1).read_unaligned() };
                // SAFETY (the string arms): the insert's argument is a NUL-terminated
                // string of the width its `!printf!` names (checked non-null first).
                let narrow_text = || String::from_utf8_lossy(unsafe { crate::narrow(arg as *const u8) }.unwrap_or_default()).into_owned();
                // SAFETY: as above, a wide string.
                let wide_text = || unsafe { crate::wide_string(arg as *const u16) }.unwrap_or_default();
                match spec.as_str() {
                    "s" | "ls" | "ws" | "S" | "hs" if arg == 0 => return None,
                    "hs" => text.push_str(&narrow_text()),
                    "s" if narrow => text.push_str(&narrow_text()),
                    "s" | "ls" | "ws" | "S" => text.push_str(&wide_text()),
                    "d" | "i" => text.push_str(&(arg as u32 as i32).to_string()),
                    "u" => text.push_str(&(arg as u32).to_string()),
                    "x" => text.push_str(&format!("{:x}", arg as u32)),
                    "X" => text.push_str(&format!("{:X}", arg as u32)),
                    "p" => text.push_str(&format!("{arg:016X}")),
                    _ => return None,
                }
            }
            other => text.push(other),
        }
    }
    Some(text)
}

/// A block the caller frees with `LocalFree`, which `sunset-linux-mem` implements
/// as libc's `free`: `malloc`'d.
fn local_alloc(size: usize) -> *mut u8 {
    // SAFETY: a plain allocation.
    unsafe { libc::malloc(size.max(1)).cast() }
}

const ALLOCATE_BUFFER: u32 = 0x100;
const IGNORE_INSERTS: u32 = 0x200;
const FROM_STRING: u32 = 0x400;
const FROM_HMODULE: u32 = 0x800;
const FROM_SYSTEM: u32 = 0x1000;
const ARGUMENT_ARRAY: u32 = 0x2000;
const MAX_WIDTH_MASK: u32 = 0xFF;

/// The text of a `FormatMessage` call, or `None` (`ERROR_INVALID_PARAMETER`).
fn message(flags: u32, source: *const c_void, id: u32, args: *const c_void, narrow: bool) -> Option<String> {
    let text = match flags & (FROM_STRING | FROM_SYSTEM | FROM_HMODULE) {
        f if f & FROM_STRING != 0 && !source.is_null() => {
            let format = if narrow {
                // SAFETY: a NUL-terminated narrow message.
                String::from_utf8_lossy(unsafe { crate::narrow(source.cast()) }.unwrap_or_default()).into_owned()
            } else {
                // SAFETY: a NUL-terminated wide message.
                unsafe { crate::wide_string(source.cast()) }.unwrap_or_default()
            };
            let args = match () {
                () if flags & IGNORE_INSERTS != 0 => None,
                () if flags & ARGUMENT_ARRAY != 0 => Some(args.cast::<u64>()),
                // SAFETY: without `ARGUMENT_ARRAY`, `args` is a `va_list *`.
                () if !args.is_null() => Some(unsafe { args.cast::<*const u64>().read() }),
                () => Some(std::ptr::null()),
            };
            return expand(&format, args, narrow);
        }
        f if f & FROM_SYSTEM != 0 => system_message(id),
        _ => return None,
    };
    Some(if flags & MAX_WIDTH_MASK == MAX_WIDTH_MASK { text.trim_end_matches("\r\n").to_owned() } else { text })
}

pub(crate) extern "win64" fn FormatMessageW(flags: u32, source: *const c_void, id: u32, _language: u32, out: *mut u16, size: u32, args: *const c_void) -> u32 {
    if out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let Some(text) = message(flags, source, id, args, false) else {
        return fail(ERROR_INVALID_PARAMETER, 0);
    };
    let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let len = (units.len() - 1) as u32;
    if flags & ALLOCATE_BUFFER != 0 {
        // SAFETY: a fresh block of the size copied, which the caller frees with `LocalFree`.
        unsafe {
            let block = local_alloc(units.len() * 2).cast::<u16>();
            if block.is_null() {
                return fail(ERROR_NOT_ENOUGH_MEMORY, 0);
            }
            std::ptr::copy_nonoverlapping(units.as_ptr(), block, units.len());
            out.cast::<*mut u16>().write(block);
        }
        return len;
    }
    if units.len() > size as usize {
        return fail(ERROR_INSUFFICIENT_BUFFER, 0);
    }
    // SAFETY: the caller's buffer of `size` units.
    unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), out, units.len()) };
    len
}

pub(crate) extern "win64" fn FormatMessageA(flags: u32, source: *const c_void, id: u32, _language: u32, out: *mut u8, size: u32, args: *const c_void) -> u32 {
    if out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let Some(text) = message(flags, source, id, args, true) else {
        return fail(ERROR_INVALID_PARAMETER, 0);
    };
    let mut bytes = text.into_bytes();
    bytes.push(0);
    let len = (bytes.len() - 1) as u32;
    if flags & ALLOCATE_BUFFER != 0 {
        // SAFETY: a fresh block of the size copied, which the caller frees with `LocalFree`.
        unsafe {
            let block = local_alloc(bytes.len());
            if block.is_null() {
                return fail(ERROR_NOT_ENOUGH_MEMORY, 0);
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), block, bytes.len());
            out.cast::<*mut u8>().write(block);
        }
        return len;
    }
    if bytes.len() > size as usize {
        return fail(ERROR_INSUFFICIENT_BUFFER, 0);
    }
    // SAFETY: the caller's buffer of `size` bytes.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len()) };
    len
}

pub(crate) fn exports(out: &mut Vec<crate::GuestExport>) {
    exports!(out, KERNEL;
        GetUserDefaultLocaleName::win64, GetUserPreferredUILanguages::win64,
        GetSystemPreferredUILanguages, GetThreadPreferredUILanguages, GetSystemDefaultLocaleName,
        GetUserDefaultLCID, GetSystemDefaultLCID, GetThreadLocale, GetUserDefaultLangID, GetSystemDefaultLangID,
        GetUserDefaultUILanguage, GetSystemDefaultUILanguage, GetUserDefaultGeoName, GetUserGeoID,
        LocaleNameToLCID, LCIDToLocaleName, IsValidLocaleName, IsValidLocale, ResolveLocaleName,
        GetLocaleInfoEx, GetLocaleInfoW, GetLocaleInfoA,
        GetDateFormatEx, GetTimeFormatEx, GetDateFormatW, GetTimeFormatW,
        FormatMessageW, FormatMessageA,
    );
    let _ = GetUserDefaultLocaleNameW64;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_locales_become_windows_names() {
        assert_eq!(from_posix("fr_FR.UTF-8").as_deref(), Some("fr-FR"));
        assert_eq!(from_posix("de_DE@euro").as_deref(), Some("de-DE"));
        assert_eq!(from_posix("ja").as_deref(), Some("ja-JP"));
        assert_eq!(from_posix("C.UTF-8"), None);
        assert_eq!(from_posix("POSIX"), None);
    }

    #[test]
    fn locale_information_answers_from_the_table() {
        let fr: Vec<u16> = "fr-FR\0".encode_utf16().collect();
        let mut out = [0u16; 64];
        let n = GetLocaleInfoEx(fr.as_ptr(), LOCALE_SDECIMAL, out.as_mut_ptr(), 64);
        assert_eq!(String::from_utf16_lossy(&out[..n as usize - 1]), ",");
        let n = GetLocaleInfoEx(fr.as_ptr(), LOCALE_SISO3166CTRYNAME, out.as_mut_ptr(), 64);
        assert_eq!(String::from_utf16_lossy(&out[..n as usize - 1]), "FR");
        assert_eq!(GetLocaleInfoEx(fr.as_ptr(), LOCALE_IDEFAULTANSICODEPAGE | LOCALE_RETURN_NUMBER, out.as_mut_ptr(), 2), 2);
        // SAFETY: the two units just written.
        assert_eq!(unsafe { out.as_ptr().cast::<u32>().read_unaligned() }, 1252);
        assert_eq!(LocaleNameToLCID(fr.as_ptr(), 0), 0x040C);
        let n = GetLocaleInfoEx(fr.as_ptr(), 0x7777, out.as_mut_ptr(), 64);
        assert_eq!((n, sunset_linux_core::last_error()), (0, ERROR_INVALID_FLAGS));
    }

    #[test]
    fn pictures_format_dates_and_times() {
        let t = SYSTEMTIME { wYear: 2026, wMonth: 12, wDayOfWeek: 6, wDay: 5, wHour: 14, wMinute: 7, wSecond: 9, wMilliseconds: 0 };
        assert_eq!(picture("dddd, MMMM d, yyyy", &t), "Saturday, December 5, 2026");
        assert_eq!(picture("dd/MM/yy", &t), "05/12/26");
        assert_eq!(picture("h:mm:ss tt", &t), "2:07:09 PM");
        assert_eq!(picture("HH'h'mm", &t), "14h07");
        assert_eq!(picture("yyyy'年'M'月'd'日'", &t), "2026年12月5日");
    }

    #[test]
    fn format_message_formats_system_errors_and_inserts() {
        let mut out = [0u16; 128];
        let n = FormatMessageW(FROM_SYSTEM | MAX_WIDTH_MASK, std::ptr::null(), 2, 0, out.as_mut_ptr(), 128, std::ptr::null());
        assert_eq!(String::from_utf16_lossy(&out[..n as usize]), "The system cannot find the file specified.");
        let format: Vec<u16> = "%1 has %2!d! items%n\0".encode_utf16().collect();
        let name: Vec<u16> = "Bag\0".encode_utf16().collect();
        let args = [name.as_ptr() as u64, 7u64];
        let n = FormatMessageW(FROM_STRING | ARGUMENT_ARRAY, format.as_ptr().cast(), 0, 0, out.as_mut_ptr(), 128, args.as_ptr().cast());
        assert_eq!(String::from_utf16_lossy(&out[..n as usize]), "Bag has 7 items\r\n");
    }

    #[test]
    fn ui_languages_are_a_double_terminated_list() {
        let (mut count, mut size) = (0u32, 0u32);
        // SAFETY: local out values, then a buffer of the size asked.
        unsafe {
            assert_eq!(GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, std::ptr::null_mut(), &mut size), 1);
            assert!(count >= 1 && size >= 3);
            let mut names = vec![0u16; size as usize];
            assert_eq!(GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, names.as_mut_ptr(), &mut size), 1);
            assert_eq!(&names[names.len() - 2..], &[0, 0]);
        }
    }
}
