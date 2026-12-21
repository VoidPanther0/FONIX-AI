// Port of FONIX-GEN1/Fonix/services/memory/normalize.js.
//
// The "ear" of Memory Core: text into one shape for storage and search - a
// folded form (same script, spelling variants merged) and a consonant skeleton
// (Latin, Urdu and Devanagari share one). Fully ported; no Electron, no DB.
//
// Not ported exactly: the full Unicode NFKC/NFD tables (std has none), so only
// the common Latin-1 diacritics are decomposed and a handful of extended Latin
// letters are left as they are. Arabic / Devanagari mappings are explicit.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Number,
    Latin,
    Urdu,
    Devanagari,
    Other,
}

pub struct Normalized {
    pub fold: String,
    pub skel: String,
    pub script: &'static str,
}

impl Normalized {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({ "fold": &self.fold, "skel": &self.skel, "script": self.script })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryToken {
    pub raw: String,
    pub fold: String,
    pub skel: String,
}

impl QueryToken {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({ "raw": &self.raw, "fold": &self.fold, "skel": &self.skel })
    }
}

// ── Character classes ───────────────────────────────────────────────────────

fn is_mark(c: char) -> bool {
    let n = c as u32;
    (0x0300..=0x036f).contains(&n)
        || (0x0610..=0x061a).contains(&n)
        || (0x064b..=0x065f).contains(&n)
        || n == 0x0670
        || (0x06d6..=0x06dc).contains(&n)
        || (0x06df..=0x06e4).contains(&n)
        || (0x06e7..=0x06e8).contains(&n)
        || (0x06ea..=0x06ed).contains(&n)
        || (0x0900..=0x0903).contains(&n)
        || (0x093a..=0x094f).contains(&n)
        || (0x0951..=0x0957).contains(&n)
        || (0x0962..=0x0963).contains(&n)
        || (0x20d0..=0x20f0).contains(&n)
        || (0xfe00..=0xfe0f).contains(&n)
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || is_mark(c)
}

fn is_invisible(c: char) -> bool {
    let n = c as u32;
    n == 0x00ad
        || (0x02bb..=0x02bc).contains(&n)
        || (0x0300..=0x036f).contains(&n)
        || (0x0610..=0x061a).contains(&n)
        || n == 0x061c
        || n == 0x0640
        || (0x064b..=0x065f).contains(&n)
        || n == 0x0670
        || (0x06d6..=0x06dc).contains(&n)
        || (0x06df..=0x06e4).contains(&n)
        || (0x06e7..=0x06e8).contains(&n)
        || (0x06ea..=0x06ed).contains(&n)
        || n == 0x180e
        || (0x200b..=0x200f).contains(&n)
        || (0x202a..=0x202e).contains(&n)
        || (0x2060..=0x2064).contains(&n)
        || n == 0xfeff
        || (0x20d0..=0x20f0).contains(&n)
        || (0xfe00..=0xfe0f).contains(&n)
}

fn is_any_apostrophe(c: char) -> bool {
    matches!(
        c,
        '\'' | '`' | '\u{2018}' | '\u{2019}' | '\u{00b4}' | '\u{02bb}' | '\u{02bc}'
    )
}

fn is_digit_sep(c: char) -> bool {
    c == ',' || c == '\u{060c}' || c == '\u{066c}'
}

/// `([0-9])[seps](?=(?:[0-9]{2}[seps]){0,4}[0-9]{3}(?![0-9]))`
fn thousands_lookahead(chars: &[char], mut i: usize) -> bool {
    for _ in 0..=4 {
        if i + 2 < chars.len()
            && chars[i].is_ascii_digit()
            && chars[i + 1].is_ascii_digit()
            && is_digit_sep(chars[i + 2])
        {
            i += 3;
            continue;
        }
        break;
    }
    if i + 3 <= chars.len() && chars[i..i + 3].iter().all(|c| c.is_ascii_digit()) {
        return i + 3 == chars.len() || !chars[i + 3].is_ascii_digit();
    }
    false
}

fn remove_thousands(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (i, &c) in chars.iter().enumerate() {
        if is_digit_sep(c) && i > 0 && chars[i - 1].is_ascii_digit() && thousands_lookahead(&chars, i + 1) {
            continue;
        }
        out.push(c);
    }
    out
}

fn remove_possessive(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if is_any_apostrophe(c) && i + 1 < chars.len() && chars[i + 1] == 's' && i > 0 && chars[i - 1].is_alphabetic() {
            let after = chars.get(i + 2);
            let glued = matches!(after, Some(a) if a.is_alphanumeric() || is_mark(*a));
            if !glued {
                i += 2;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

fn remove_inner_apostrophes(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (i, &c) in chars.iter().enumerate() {
        if is_any_apostrophe(c)
            && i > 0
            && i + 1 < chars.len()
            && chars[i - 1].is_alphabetic()
            && chars[i + 1].is_alphabetic()
        {
            continue;
        }
        out.push(c);
    }
    out
}

fn map_letter_variant(c: char) -> char {
    match c {
        '\u{064a}' | '\u{0649}' | '\u{06d0}' => '\u{06cc}',
        '\u{0643}' | '\u{06aa}' => '\u{06a9}',
        '\u{0647}' | '\u{0629}' | '\u{06c0}' | '\u{06c2}' | '\u{06c3}' | '\u{06d5}' => '\u{06c1}',
        '\u{0623}' | '\u{0625}' | '\u{0671}' => '\u{0627}',
        '\u{06d3}' => '\u{06d2}',
        '\u{0901}' => '\u{0902}',
        _ => c,
    }
}

fn ascii_digit(c: char) -> Option<char> {
    let n = c as u32;
    let zero = if (0x0660..=0x0669).contains(&n) {
        0x0660
    } else if (0x06f0..=0x06f9).contains(&n) {
        0x06f0
    } else if (0x0966..=0x096f).contains(&n) {
        0x0966
    } else {
        return None;
    };
    char::from_u32('0' as u32 + (n - zero))
}

fn latin_special(c: char) -> Option<&'static str> {
    match c {
        'ß' => Some("ss"),
        'æ' => Some("ae"),
        'œ' => Some("oe"),
        'ø' => Some("o"),
        'đ' => Some("d"),
        'ł' => Some("l"),
        'ı' => Some("i"),
        'þ' => Some("th"),
        'ð' => Some("d"),
        _ => None,
    }
}

/// Best-effort diacritic stripping for the Latin-1 block (no NFD in std).
fn strip_latin_diacritic(c: char) -> Option<char> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ō' | 'ŏ' | 'ő' | 'ő' => 'o',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ś' | 'ŝ' | 'ş' | 'š' => 's',
        'ź' | 'ż' | 'ž' => 'z',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' | 'ħ' => 'h',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ł' => 'l',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ţ' | 'ť' => 't',
        'ŵ' => 'w',
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' | 'Ă' | 'Ą' => 'A',
        'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' => 'E',
        'Ì' | 'Í' | 'Î' | 'Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' => 'I',
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ō' | 'Ŏ' | 'Ő' => 'O',
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' => 'U',
        'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' => 'C',
        'Ñ' | 'Ń' | 'Ņ' | 'Ň' => 'N',
        'Ý' | 'Ÿ' | 'Ŷ' => 'Y',
        'Ś' | 'Ŝ' | 'Ş' | 'Š' => 'S',
        'Ź' | 'Ż' | 'Ž' => 'Z',
        'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' => 'G',
        'Ĥ' | 'Ħ' => 'H',
        'Ĵ' => 'J',
        'Ķ' => 'K',
        'Ĺ' | 'Ļ' | 'Ľ' | 'Ł' => 'L',
        'Ŕ' | 'Ŗ' | 'Ř' => 'R',
        'Ţ' | 'Ť' => 'T',
        'Ŵ' => 'W',
        _ => return None,
    })
}

fn is_latin_extended(c: char) -> bool {
    let n = c as u32;
    (0x00c0..=0x024f).contains(&n) || (0x1e00..=0x1eff).contains(&n)
}

// ── 1. Cleanup ──────────────────────────────────────────────────────────────

pub fn canon_words(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut s = text.to_lowercase();
    if s.chars().any(is_any_apostrophe) {
        s = remove_possessive(&s);
    }
    if s.is_ascii() {
        let s = remove_thousands(&s);
        let s = remove_inner_apostrophes(&s);
        return s
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect();
    }

    let mut cleaned = String::with_capacity(s.len());
    for c in s.chars() {
        if is_latin_extended(c) {
            if let Some(special) = latin_special(c) {
                cleaned.push_str(special);
            } else if let Some(base) = strip_latin_diacritic(c) {
                cleaned.push(base);
            }
            // shortcut: extended Latin without a table entry is kept as is, no NFD.
            else {
                cleaned.push(c);
            }
            continue;
        }
        if is_invisible(c) {
            continue;
        }
        cleaned.push(map_letter_variant(c));
    }
    let mut digits = String::with_capacity(cleaned.len());
    for c in cleaned.chars() {
        digits.push(ascii_digit(c).unwrap_or(c));
    }
    let s = remove_thousands(&digits);
    let s = remove_inner_apostrophes(&s);

    let mut spaced = String::with_capacity(s.len());
    for c in s.chars() {
        if is_word_char(c) {
            spaced.push(c);
        } else {
            spaced.push(' ');
        }
    }

    // Script edges: "WhatsAppپر" / "5بجے" split into two words.
    let chars: Vec<char> = spaced.chars().collect();
    let mut out = String::with_capacity(spaced.len() + 8);
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 {
            let p = chars[i - 1];
            let edge = (is_latin_or_digit(p) && is_arabic_char(c))
                || (is_arabic_char(p) && (is_latin_or_digit(c) || is_deva_char(c)))
                || (is_deva_char(p) && (is_latin_or_digit(c) || is_arabic_char(c)));
            if edge {
                out.push(' ');
            }
        }
        out.push(c);
    }
    out.split_whitespace().map(str::to_string).collect()
}

fn is_latin_or_digit(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

fn is_arabic_char(c: char) -> bool {
    let n = c as u32;
    (0x0600..=0x06ff).contains(&n) || (0x0750..=0x077f).contains(&n)
}

fn is_deva_char(c: char) -> bool {
    (0x0900..=0x097f).contains(&(c as u32))
}

fn kind_of(word: &str) -> Kind {
    for c in word.chars() {
        if c.is_ascii_digit() {
            continue;
        }
        if c.is_ascii_lowercase() {
            return Kind::Latin;
        }
        let n = c as u32;
        if (0x0600..=0x06ff).contains(&n) || (0x0750..=0x077f).contains(&n) {
            return Kind::Urdu;
        }
        if (0x0900..=0x097f).contains(&n) {
            return Kind::Devanagari;
        }
        return Kind::Other;
    }
    Kind::Number
}

// ── 2. Roman Urdu folding ──────────────────────────────────────────────────

fn phonetic(word: &str) -> String {
    let chars: Vec<char> = word.chars().collect();
    let mut s = String::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == 'p' && chars.get(i + 1) == Some(&'h') {
            s.push('f');
            i += 2;
            continue;
        } else if ch == 'c' {
            let mut j = i + 1;
            while chars.get(j) == Some(&'c') {
                j += 1;
            }
            let next = chars.get(j).copied();
            i = j;
            if next != Some('k') && next != Some('q') && next != Some('x') {
                s.push('c');
            }
            continue;
        } else if ch == 'q' {
            s.push('k');
        } else if ch == 'w' {
            s.push('v');
        } else if ch == 'x' {
            s.push_str("ks");
        } else {
            s.push(ch);
        }
        i += 1;
    }

    let src: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut last = '\0';
    let mut i = 0;
    while i < src.len() {
        let mut ch = src[i];
        if ch.is_ascii_lowercase() {
            let mut end = i + 1;
            while end < src.len() && src[end] == ch {
                end += 1;
            }
            if ch == 'c' && src.get(end) == Some(&'h') && last == 'h' && out.ends_with("ch") {
                i = end;
                continue;
            }
            if end - i > 1 {
                if ch == 'e' {
                    ch = 'i';
                } else if ch == 'o' {
                    ch = 'u';
                }
                i = end - 1;
            }
            if ch == last {
                i += 1;
                continue;
            }
        }
        out.push(ch);
        last = ch;
        i += 1;
    }
    let count = out.chars().count();
    if count >= 5 && (out.ends_with("ay") || out.ends_with("ey")) {
        let base = &out[..out.len() - 2];
        out = if base.ends_with('e') { base.to_string() } else { format!("{base}e") };
    }
    out
}

const ROMAN_VARIANTS_SRC: &str = "\
hai: hay hy he hae
hain: hein hen hyn
hun: hoon hu houn
tha: thi the thay thy
nahi: nahin nai nhi nahe nhe nahein nhin
kya: kia
kyun: kyu kiun q kyon kiyun kion
kyunki: kyunke kyuki kyuke kiunke kiunki kyonki kyonke
kaise: kese kaisy kesy
kaisa: kesa
kaisi: kesi
mein: main me mai mei
maine: mene meine mne
mujhe: muje mujhy mjhe mjy
mere: mery
apne: apny
uske: usky
iske: isky
unke: unky
tujhe: tuje tujhy
ke: kay k ky
se: say sy
aur: or aor
to: tou toh
wo: woh voh
ye: yeh yh
bhi: bhy
hum: ham
theek: thik teek thek thk
bohat: bahut bhot bht boht bohot bahot buhat bohut
acha: achcha achchha
raha: rha
rahi: rhi
rahe: rhe rahy rhy
kar: kr
karna: krna
karne: krne krny
karni: krni
karo: kro
karta: krta
karti: krti
karte: krte krty
karke: krke
karen: kren karein karain
liye: liay lye liey
liya: lia lya
diya: dia dya
diye: diay
kiye: kiay kie
gaya: gya geya
gayi: gai gyi
gaye: gae gye gaey
hua: hwa huwa
hue: huay huey
chahiye: chahye chaiye chahie chaheye chahiay
sakta: skta
sakti: skti
sakte: skte
phir: fir phr pher
lekin: lkn laikin lakin
agar: agr
sath: sth
pehle: pahle phle pehly
zyada: ziada ziyada zyda zayada
thora: thoda
thori: thodi
kuch: kch kuj
abhi: abi
sirf: srf
bilkul: bikul blkl bilkol
zaroor: zrur zror
shayad: shyd shaid shayd
jaldi: jldi
ghalat: galat
matlab: mtlb matlb
pata: pta
yahan: yaha yhan
wahan: waha whan
kaun: kon koun
kitna: ktna
kitni: ktni
kitne: ktne
shukriya: shukria shukrya
han: hn
please: plz pls
thanks: thnx thx tnx thnks
ok: okay okey oky
message: msg
";

fn variant_to_canon() -> &'static HashMap<String, String> {
    static MAP: OnceLock<HashMap<String, String>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map: HashMap<String, String> = HashMap::new();
        let groups: Vec<(String, Vec<&'static str>)> = ROMAN_VARIANTS_SRC
            .lines()
            .filter_map(|line| {
                let (canon, list) = line.split_once(':')?;
                Some((phonetic(canon.trim()), list.split_whitespace().collect()))
            })
            .collect();
        for (canon, list) in &groups {
            for v in list {
                if *v != canon.as_str() && !map.contains_key(*v) {
                    map.insert((*v).to_string(), canon.clone());
                }
            }
        }
        for (canon, list) in &groups {
            for v in list {
                let key = phonetic(v);
                if key != canon.as_str() && !map.contains_key(&key) {
                    map.insert(key, canon.clone());
                }
            }
        }
        for (canon, _) in &groups {
            map.remove(canon);
        }
        map
    })
}

fn fold_latin(word: &str) -> String {
    let map = variant_to_canon();
    if let Some(direct) = map.get(word) {
        return direct.clone();
    }
    let w = phonetic(word);
    map.get(&w).cloned().unwrap_or(w)
}

fn fold_word(word: &str, kind: Kind) -> String {
    match kind {
        Kind::Latin => fold_latin(word),
        Kind::Devanagari => word.replace('\u{093c}', ""),
        _ => word.to_string(),
    }
}

// ── 3. Consonant skeleton ───────────────────────────────────────────────────

fn skel_latin(w: &str) -> String {
    let chars: Vec<char> = w.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        let mut add = String::new();
        if ch == 's' && chars.get(i + 1) == Some(&'c') && chars.get(i + 2) == Some(&'h') {
            add.push_str("sk");
            i += 2;
        } else if ch == 't'
            && chars.get(i + 1) == Some(&'i')
            && chars.get(i + 2) == Some(&'o')
            && chars.get(i + 3) == Some(&'n')
        {
            add.push_str("sn");
            i += 3;
        } else if ch == 'c' {
            let next = chars.get(i + 1).copied();
            if next == Some('h') {
                add.push('c');
                i += 1;
            } else if matches!(next, Some('e') | Some('i') | Some('y')) {
                add.push('s');
            } else {
                add.push('k');
            }
        } else if matches!(ch, 'a' | 'e' | 'i' | 'o' | 'u' | 'y' | 'v' | 'w') {
            i += 1;
            continue;
        } else {
            add.push(ch);
        }
        let aspirated = matches!(add.chars().last(), Some('b' | 'c' | 'd' | 'g' | 'j' | 'k' | 'r' | 's' | 't'));
        out.push_str(&add);
        if chars.get(i + 1) == Some(&'h') && aspirated {
            i += 1;
        }
        i += 1;
    }
    if out.ends_with('h') { let _ = out.pop(); }
    out
}

fn skel_urdu_char(c: char) -> Option<char> {
    Some(match c {
        'ب' => 'b', 'پ' => 'p', 'ت' => 't', 'ٹ' => 't', 'ث' => 's', 'ج' => 'j', 'چ' => 'c', 'ح' => 'h',
        'خ' => 'k', 'د' => 'd', 'ڈ' => 'd', 'ذ' => 'z', 'ر' => 'r', 'ڑ' => 'r', 'ز' => 'z', 'ژ' => 'z',
        'س' => 's', 'ش' => 's', 'ص' => 's', 'ض' => 'z', 'ط' => 't', 'ظ' => 'z', 'غ' => 'g', 'ف' => 'f',
        'ق' => 'k', 'ک' => 'k', 'گ' => 'g', 'ل' => 'l', 'م' => 'm', 'ن' => 'n', 'ں' => 'n', 'ہ' => 'h',
        _ => return None,
    })
}

fn skel_urdu(word: &str) -> String {
    let chars: Vec<char> = word.chars().collect();
    let mut out = String::new();
    for (i, &ch) in chars.iter().enumerate() {
        if ch == 'ھ' {
            if i > 0 && chars[i - 1] == 'پ' {
                let _ = out.pop();
                out.push('f');
            }
            continue;
        }
        if let Some(mapped) = skel_urdu_char(ch) {
            out.push(mapped);
        }
    }
    if out.ends_with('h') { let _ = out.pop(); }
    out
}

fn skel_deva_char(c: char) -> Option<char> {
    Some(match c {
        'क' => 'k', 'ख' => 'k', 'ग' => 'g', 'घ' => 'g', 'ङ' => 'n', 'च' => 'c', 'छ' => 'c', 'ज' => 'j',
        'झ' => 'j', 'ञ' => 'n', 'ट' => 't', 'ठ' => 't', 'ड' => 'd', 'ढ' => 'd', 'ण' => 'n', 'त' => 't',
        'थ' => 't', 'द' => 'd', 'ध' => 'd', 'न' => 'n', 'ऩ' => 'n', 'प' => 'p', 'फ' => 'f', 'ब' => 'b',
        'भ' => 'b', 'म' => 'm', 'र' => 'r', 'ऱ' => 'r', 'ल' => 'l', 'ळ' => 'l', 'ऴ' => 'l', 'श' => 's',
        'ष' => 's', 'स' => 's', 'ह' => 'h', 'ऋ' => 'r', 'ृ' => 'r',
        _ => return None,
    })
}

fn skel_deva_nukta(c: char) -> Option<char> {
    Some(match c {
        'ज' => 'z', 'झ' => 'z', 'ड' => 'r', 'ढ' => 'r',
        _ => return None,
    })
}

fn is_deva_labial(c: char) -> bool {
    matches!(c, 'प' | 'फ' | 'ब' | 'भ' | 'म')
}

fn skel_devanagari(word: &str) -> String {
    let chars: Vec<char> = word.chars().collect();
    let mut out = String::new();
    let mut joined = false;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\u{094d}' {
            joined = true;
            i += 1;
            continue;
        }
        let mapped = if ch == '\u{0902}' {
            if chars.get(i + 1).copied().map(is_deva_labial).unwrap_or(false) { Some('m') } else { Some('n') }
        } else if ch == 'ज' && chars.get(i + 1) == Some(&'\u{094d}') && chars.get(i + 2) == Some(&'ञ') {
            i += 2;
            Some('g')
        } else if chars.get(i + 1) == Some(&'\u{093c}') {
            i += 1;
            skel_deva_nukta(ch).or_else(|| skel_deva_char(ch))
        } else {
            skel_deva_char(ch)
        };
        if let Some(m) = mapped {
            if !(joined && out.ends_with(m)) {
                out.push(m);
            }
        }
        joined = false;
        i += 1;
    }
    if out.ends_with('h') { let _ = out.pop(); }
    out
}

fn skel_word(word: &str, kind: Kind, folded: &str) -> String {
    if kind == Kind::Number {
        return word.to_string();
    }
    let s = match kind {
        Kind::Latin => skel_latin(folded),
        Kind::Urdu => skel_urdu(word),
        Kind::Devanagari => skel_devanagari(word),
        _ => String::new(),
    };
    if s.chars().count() >= 2 { s } else { String::new() }
}

// ── 4. Stopwords ───────────────────────────────────────────────────────────

const STOPWORD_SOURCE: &str = r#"
a the and or if of to in on at by for from with as is are was were be being
have has had does did not no so than that this these those there here it its
i me my we us our you your he him his she her they them their
what which who whom when where why how can could would should
about into over under again very just also too only
im ive dont doesnt didnt cant wont isnt arent wasnt please ok yes hi hello hey
hai hain hun ho hoga hogi honge hota hoti hote hona hua hui hue tha
ka ki ke ko se ne par pe mein tak ya aur lekin magar agar to bhi hi na nahi
kya kyun kyunki kaise kaisa kaisi kab kahan kaun kis kisi koi kuch kitna kitni kitne
jo jab jaise jis ye wo is us in un yahan wahan aisa aise aisi itna itni itne
mujhe mujh mujhko tujhe tum tu hum mera meri mere tera teri tere hamara hamari hamare
maine tumne usne isne humne unhone inhone kisne jisne ga gi ge
tumhara tumhari tumhare apka apki apke uska uski uske iska iski iske unka unki unke inka inki inke
apna apni apne usko isko unko inko usay isay unhe unhen inhe inhen
kar karna karne karni karo karta karti karte karke karen karun karunga karungi karenge kiya kiye
raha rahi rahe gaya gayi gaye liya liye sakta sakti sakte chahiye wala wale
phir bohat zyada sirf bas ab acha yaar ji han
کا کی کے کو سے نے پر پہ میں تک یا اور لیکن مگر اگر تو بھی ہی نہ نہیں کہ
ہے ہیں ہوں ہو ہوگا ہوگی ہوتا ہوتی ہوتے ہونا ہوا ہوئی ہوئے تھا تھی تھے تھیں گا گی گے
کیا کیوں کیونکہ کیسے کیسا کیسی کب کہاں کون کس کسی کوئی کچھ کتنا کتنی کتنے
جو جب جیسے جس یہ وہ اس ان یہاں وہاں ایسا ایسے ایسی اتنا اتنی اتنے
مجھے مجھ تجھے تم تو آپ ہم میرا میری میرے تیرا تیری تیرے ہمارا ہماری ہمارے
تمہارا تمہاری تمہارے اپنا اپنی اپنے اسے انہیں انہوں
کر کرنا کرنے کرنی کرو کرتا کرتی کرتے کرکے کریں کروں کیے
رہا رہی رہے گیا گئی گئے لیا لیے لئے سکتا سکتی سکتے چاہیے چاہئے والا والی والے
پھر بہت زیادہ صرف اب اچھا یار جی ہاں
का की के को से ने पर पे में तक या और लेकिन मगर अगर तो भी ही न नहीं कि
है हैं हूँ हो होगा होगी होता होती होते होना हुआ हुई हुए था थी थे थीं गा गी गे मैं नही
क्या क्यों क्योंकि कैसे कैसा कैसी कब कहाँ कौन किस किसी कोई कुछ कितना कितनी कितने
जो जब जैसे जिस यह ये वह वो इस उस इन उन यहाँ वहाँ ऐसा ऐसे ऐसी इतना इतनी इतने
मुझे मुझ तुझे तुम तू आप हम मेरा मेरी मेरे तेरा तेरी तेरे हमारा हमारी हमारे
तुम्हारा तुम्हारी तुम्हारे अपना अपनी अपने उसे उन्हें इन्हें
कर करना करने करनी करो करता करती करते करके करें करूँ किया किए किये
रहा रही रहे गया गई गयी गए गये लिया लिए लिये सकता सकती सकते चाहिए वाला वाली वाले
फिर बहुत ज़्यादा सिर्फ़ अब अच्छा यार जी हाँ
"#;

pub fn stopwords() -> &'static HashSet<String> {
    static SET: OnceLock<HashSet<String>> = OnceLock::new();
    SET.get_or_init(|| {
        let mut set = HashSet::new();
        for line in STOPWORD_SOURCE.lines() {
            for word in canon_words(line) {
                let kind = kind_of(&word);
                set.insert(fold_word(&word, kind));
            }
        }
        set
    })
}

// ── 5. Public functions ────────────────────────────────────────────────────

fn is_arabic_letter(c: char) -> bool {
    let n = c as u32;
    ((0x0620..=0x064a).contains(&n)
        || (0x066e..=0x06d5).contains(&n) && n != 0x0670 && n != 0x06d4
        || (0x06ee..=0x06ef).contains(&n)
        || (0x06fa..=0x06ff).contains(&n)
        || (0x0750..=0x077f).contains(&n)
        || (0xfb50..=0xfdff).contains(&n)
        || (0xfe70..=0xfefc).contains(&n))
}

fn is_devanagari_letter(c: char) -> bool {
    let n = c as u32;
    (0x0904..=0x0939).contains(&n)
        || n == 0x093d
        || n == 0x0950
        || (0x0958..=0x0961).contains(&n)
        || (0x0972..=0x097f).contains(&n)
}

fn is_latin_letter(c: char) -> bool {
    let n = c as u32;
    c.is_ascii_alphabetic()
        || ((0x00c0..=0x024f).contains(&n) && n != 0x00d7 && n != 0x00f7)
        || (0x1e00..=0x1eff).contains(&n)
}

/// Text's script, counted by letters. Two scripts at 20%+ each = "mixed".
pub fn detect_script(text: &str) -> &'static str {
    if text.is_empty() {
        return "other";
    }
    let mut urdu = 0usize;
    let mut devanagari = 0usize;
    let mut latin = 0usize;
    let mut other = 0usize;
    for c in text.chars() {
        if (c as u32) < 0x80 {
            if is_latin_letter(c) {
                latin += 1;
            }
        } else if is_arabic_letter(c) {
            urdu += 1;
        } else if is_devanagari_letter(c) {
            devanagari += 1;
        } else if is_latin_letter(c) {
            latin += 1;
        } else if c.is_alphabetic() && !is_arabic_char(c) && !is_deva_char(c) {
            other += 1;
        }
    }
    let total = urdu + devanagari + latin + other;
    if total == 0 {
        return "other";
    }
    let shares = [("urdu", urdu), ("devanagari", devanagari), ("latin", latin), ("other", other)];
    if shares.iter().filter(|(_, n)| *n as f64 / total as f64 >= 0.2).count() >= 2 {
        return "mixed";
    }
    let mut best = shares[0];
    for &(name, n) in &shares[1..] {
        if n > best.1 {
            best = (name, n);
        }
    }
    best.0
}

/// Words folded and joined with spaces.
pub fn fold_text(text: &str) -> String {
    let words = canon_words(text);
    let folded: Vec<String> = words.iter().map(|w| fold_word(w, kind_of(w))).collect();
    folded.join(" ")
}

/// Consonant skeleton of every word, joined with spaces.
pub fn skeleton(text: &str) -> String {
    let mut out = Vec::new();
    for word in canon_words(text) {
        let kind = kind_of(&word);
        let folded = if kind == Kind::Latin { fold_latin(&word) } else { word.clone() };
        let s = skel_word(&word, kind, &folded);
        if !s.is_empty() {
            out.push(s);
        }
    }
    out.join(" ")
}

/// Store and search both go through this.
pub fn normalize_for_search(text: &str) -> Normalized {
    let mut folds = Vec::new();
    let mut skels = Vec::new();
    for word in canon_words(text) {
        let kind = kind_of(&word);
        let fold = fold_word(&word, kind);
        skels_push(&mut skels, &skel_word(&word, kind, &fold));
        folds.push(fold);
    }
    Normalized { fold: folds.join(" "), skel: skels.join(" "), script: detect_script(text) }
}

fn skels_push(skels: &mut Vec<String>, s: &str) {
    if !s.is_empty() {
        skels.push(s.to_string());
    }
}

/// Useful query words, stopwords removed.
pub fn query_tokens(text: &str) -> Vec<QueryToken> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let stops = stopwords();
    for word in canon_words(text) {
        let kind = kind_of(&word);
        let fold = fold_word(&word, kind);
        if kind != Kind::Number && (word.chars().count() < 2 || fold.chars().count() < 2) {
            continue;
        }
        if stops.contains(&fold) || seen.contains(&fold) {
            continue;
        }
        seen.insert(fold.clone());
        let skel = skel_word(&word, kind, &fold);
        out.push(QueryToken { raw: word, fold, skel });
    }
    out
}

/// Stable content hash: spelling, spacing and punctuation do not change it.
/// shortcut: FNV-1a 64 instead of SHA-256 (no crypto in std); hashes are only
/// compared within one store, so the shorter hex is fine. Upgrade if hashes
/// must match the JS database.
pub fn content_hash(text: &str) -> String {
    let folded: String = fold_text(text).chars().filter(|c| *c != ' ').collect();
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in folded.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}
