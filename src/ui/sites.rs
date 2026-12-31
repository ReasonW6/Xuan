//! Icons of the sites that links lead to, and pictures of pages that a text was copied from.
//!
//! Each site is asked itself, so no service learns what was copied, and the site only learns that
//! someone wants its icon: the address of the page, which may contain secrets, is never sent.

use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{GlobalFree, HGLOBAL};
use windows::Win32::Globalization::IdnToAscii;
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::UI::Shell::{PathMatchSpecW, UrlCombineW};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use super::canvas::{Bitmap, Canvas};
use super::html;
use crate::clipboard::complete_link;
use crate::image;
use crate::store::SiteIcon;
use crate::win::{Result, from_wide, now_ms};

/// Length of the longer side of an icon in the history.
const LENGTH: u32 = 64;
/// A smaller one would be blurred, so a better one is looked for.
const ENOUGH: u32 = 32;
/// Icons in the history that are asked for again some day are the ones that change, those of sites
/// without one may exist by then, and a site that did not answer may do so soon.
const HOUR: i64 = 60 * 60 * 1000;
const FOUND: i64 = 60 * 24 * HOUR;
const NOT_FOUND: i64 = 7 * 24 * HOUR;
const NO_ANSWER: i64 = HOUR;

const LONGEST_ICON: usize = 1 << 20;
/// Icons are named at the beginning of a page.
const LONGEST_PAGE: usize = 1 << 19;
const MOST_REDIRECTS: usize = 5;
/// Icons of one site that are tried.
const MOST_TRIES: usize = 3;
/// For each step of a request, and for all requests to one site.
const STEP: i32 = 4000;
const PATIENCE: Duration = Duration::from_secs(12);
/// The same for a picture, which is larger.
const PATIENCE_FOR_PICTURE: Duration = Duration::from_secs(30);
const LONGEST_PICTURE: usize = 16 << 20;

/// An icon that can be drawn.
#[derive(Clone)]
pub struct Emblem {
    pub bitmap: Bitmap,
    /// How light it is, from 0 to 1, if what is behind it can be seen around it.
    pub light: Option<f32>,
}

impl Emblem {
    pub fn new(canvas: &Canvas, file: &[u8]) -> Result<Self> {
        let pixels = image::decode_premultiplied(file)?;
        let (mut light, mut covered) = (0, 0);
        for pixel in pixels.data.chunks_exact(4) {
            let [blue, green, red, alpha] = [0, 1, 2, 3].map(|index| u64::from(pixel[index]));
            light += (blue + 6 * green + 3 * red) / 10;
            covered += alpha;
        }
        let whole = pixels.data.len() as f32 / 4.0 * 255.0;
        let is_whole = covered as f32 > 0.92 * whole;
        Ok(Self {
            bitmap: canvas.create_bitmap(&pixels)?,
            light: (!is_whole).then(|| light as f32 / covered.max(1) as f32),
        })
    }
}

/// The name of the site that a link leads to, if it can have an icon: a public one on the web.
pub fn site_of(link: &str) -> Option<String> {
    let address = Address::of_link(link)?;
    Some(match address.port {
        80 | 443 => address.host,
        port => format!("{}:{port}", address.host),
    })
}

/// Whether icons are still wanted that were asked for before. They are not any more once the user
/// has switched them off or deleted them.
#[derive(Clone, Default)]
pub struct Interest(Arc<AtomicU64>);

/// The interest at the time of a request.
#[derive(Clone)]
pub struct Order {
    interest: Interest,
    number: u64,
}

impl Interest {
    pub fn order(&self) -> Order {
        Order {
            interest: self.clone(),
            number: self.0.load(Ordering::SeqCst),
        }
    }

    /// Nobody waits for the answers to earlier orders.
    pub fn end(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl Order {
    pub fn is_wanted(&self) -> bool {
        self.interest.0.load(Ordering::SeqCst) == self.number
    }
}

/// Asks the site of a link for its icon.
pub fn ask(link: &str, order: &Order) -> SiteIcon {
    // Tests do not go online.
    let (file, wait) = if cfg!(test) {
        (None, NOT_FOUND)
    } else {
        find(link, order)
    };
    SiteIcon {
        file,
        due: now_ms() + wait,
    }
}

/// The file of a picture that this page shows. The address of the page can be empty.
pub fn picture(address: &str, page: &str, order: &Order) -> Result<Vec<u8>> {
    // Tests do not go online.
    if cfg!(test) {
        return Err("没有联网".into());
    }
    load_picture(address, page, order)
}

fn load_picture(address: &str, page: &str, order: &Order) -> Result<Vec<u8>> {
    const NOTHING: &str = "没有找到图片";
    let page = Address::parse(page);
    let mut address = Address::parse(address).ok_or(NOTHING)?;
    // Browsers do the same on a page that is encrypted.
    if page.as_ref().is_some_and(|page| page.is_secure) {
        address = address.secured();
    }
    let session = Session::open(order, PATIENCE_FOR_PICTURE)?;
    match session.get(address, page.as_ref(), LONGEST_PICTURE)? {
        Answer::Found(_, file) if file.len() <= LONGEST_PICTURE => Ok(file),
        _ => Err(NOTHING.into()),
    }
}

/// The icon of a site, and when to ask again.
fn find(link: &str, order: &Order) -> (Option<Vec<u8>>, i64) {
    let Some(site) = Address::of_link(link) else {
        return (None, NOT_FOUND);
    };
    let Ok(session) = Session::open(order, PATIENCE) else {
        return (None, NO_ANSWER);
    };
    let mut best: Option<(u32, Vec<u8>)> = None;
    // Returns whether the best one is good enough.
    let mut take = |file: &[u8]| {
        if let Ok((length, file)) = image::icon(file, LENGTH)
            && best.as_ref().is_none_or(|(best, _)| *best < length)
        {
            best = Some((length, file));
        }
        best.as_ref().is_some_and(|(length, _)| *length >= ENOUGH)
    };
    // Most sites have one here, which is less to load than a page.
    let mut fails = match session.get(site.at("/favicon.ico"), None, LONGEST_ICON) {
        Ok(Answer::Found(_, file)) if take(&file) => {
            return (best.map(|(_, file)| file), FOUND);
        }
        Ok(Answer::Busy) => true,
        Ok(_) => false,
        // The page would not answer either.
        Err(_) => return (None, NO_ANSWER),
    };
    match session.get(site.at("/"), None, LONGEST_PAGE) {
        Ok(Answer::Found(page, text)) => {
            let icons = html::icons(&String::from_utf8_lossy(&text), LENGTH);
            let addresses = icons.iter().filter_map(|icon| page.join(icon));
            for address in addresses.take(MOST_TRIES) {
                match session.get(address, Some(&page), LONGEST_ICON) {
                    Ok(Answer::Found(_, file)) if take(&file) => {
                        fails = false;
                        break;
                    }
                    Ok(Answer::Found(..) | Answer::Nothing) => {}
                    Ok(Answer::Busy) | Err(_) => fails = true,
                }
            }
        }
        Ok(Answer::Nothing) => {}
        Ok(Answer::Busy) | Err(_) => fails = true,
    }
    let wait = match (&best, fails) {
        (Some(_), false) => FOUND,
        // There may be a better one.
        (Some(_), true) | (None, false) => NOT_FOUND,
        (None, true) => NO_ANSWER,
    };
    (best.map(|(_, file)| file), wait)
}

/// Something on a public site.
#[derive(Clone, Debug, PartialEq)]
struct Address {
    is_secure: bool,
    host: String,
    port: u16,
    path: String,
}

impl Address {
    fn of_link(link: &str) -> Option<Self> {
        Self::parse(&complete_link(link))
    }

    fn parse(address: &str) -> Option<Self> {
        let (scheme, rest) = address.split_once("://")?;
        let is_secure = scheme.eq_ignore_ascii_case("https");
        if !is_secure && !scheme.eq_ignore_ascii_case("http") {
            return None;
        }
        let rest = rest.split('#').next()?;
        let (place, path) = rest.split_at(rest.find(['/', '\\', '?']).unwrap_or(rest.len()));
        // Without the name and password of a user.
        let place = place.rsplit('@').next()?;
        let (host, port) = match place.rsplit_once(':') {
            Some((host, port)) => (host, port.parse().ok()?),
            None => (place, if is_secure { 443 } else { 80 }),
        };
        let host = ascii(host.trim_end_matches('.'))?;
        let path = if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("/{path}")
        };
        is_public(&host).then_some(Self {
            is_secure,
            host,
            port,
            path,
        })
    }

    fn at(&self, path: &str) -> Self {
        Self {
            path: path.to_owned(),
            ..self.clone()
        }
    }

    /// The same place with encryption, unless it has a port of its own.
    fn secured(self) -> Self {
        if self.is_secure || self.port != 80 {
            return self;
        }
        Self {
            is_secure: true,
            port: 443,
            ..self
        }
    }

    fn root(&self) -> String {
        let scheme = if self.is_secure { "https" } else { "http" };
        match (self.is_secure, self.port) {
            (true, 443) | (false, 80) => format!("{scheme}://{}", self.host),
            _ => format!("{scheme}://{}:{}", self.host, self.port),
        }
    }

    /// Where something leads that is written on this page. `None` if that is less safe.
    fn join(&self, target: &str) -> Option<Self> {
        let base = format!("{}{}", self.root(), self.path);
        let mut length = 4096;
        let mut joined = vec![0; length as usize];
        unsafe {
            let (base, target) = (HSTRING::from(base), HSTRING::from(target.trim()));
            let joined = Some(PWSTR(joined.as_mut_ptr()));
            UrlCombineW(&base, &target, joined, &mut length, 0).ok()?;
        }
        let target = Self::parse(&from_wide(joined.get(..length as usize)?))?;
        (target.is_secure || !self.is_secure).then_some(target)
    }
}

/// Whether a host is not one in the network of the user, which must not get requests because of
/// what a link or a site says. Those rarely have an icon either.
fn is_public(host: &str) -> bool {
    let Some((name, ending)) = host.rsplit_once('.') else {
        return false;
    };
    let is_name = |letter: char| letter.is_alphanumeric() || "-_.".contains(letter);
    // The ending of a number is one too.
    !name.is_empty()
        && host.chars().all(is_name)
        && ending.starts_with(|first: char| first.is_alphabetic())
        && !matches!(
            ending,
            "local"
                | "localhost"
                | "localdomain"
                | "internal"
                | "intranet"
                | "lan"
                | "home"
                | "corp"
                | "arpa"
                | "test"
                | "invalid"
        )
}

/// The name of a host as it is known to the servers for names.
fn ascii(host: &str) -> Option<String> {
    if host.is_ascii() {
        return Some(host.to_ascii_lowercase());
    }
    let host: Vec<u16> = host.encode_utf16().collect();
    let mut name = [0; 256];
    let length = unsafe { IdnToAscii(0, &host, Some(&mut name)) };
    let name = name.get(..usize::try_from(length).ok()?)?;
    (!name.is_empty()).then(|| from_wide(name).to_ascii_lowercase())
}

/// Whether the name of a host leads into the network of the user or to this computer, which the
/// name itself does not tell. Programs that hand out addresses of their own for all names, like some
/// for proxies, hide that. If a name is unknown here, a proxy may still know it.
fn leads_inside(address: &Address) -> bool {
    let found = (address.host.as_str(), address.port).to_socket_addrs();
    found.is_ok_and(|mut found| found.any(|found| is_inside(found.ip())))
}

fn is_inside(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            let [first, second, ..] = address.octets();
            address.is_private()
                || address.is_loopback()
                || address.is_link_local()
                || address.is_multicast()
                || first == 0
                || first >= 240
                // Shared by the customers of a provider.
                || (first == 100 && (64..128).contains(&second))
        }
        IpAddr::V6(address) => {
            let embedded = match address.segments() {
                [0, 0, 0, 0, 0, 0xffff, high, low] | [0x64, 0xff9b, 0, 0, 0, 0, high, low] => {
                    Some(Ipv4Addr::from((u32::from(high) << 16) | u32::from(low)))
                }
                _ => None,
            };
            address.is_loopback()
                || address.is_unspecified()
                || address.is_unique_local()
                || address.is_unicast_link_local()
                || address.is_multicast()
                || embedded.is_some_and(|address| is_inside(address.into()))
        }
    }
}

/// The proxy that the user has set in Windows.
#[derive(Default)]
struct Proxy {
    /// One for all requests, or for each scheme.
    servers: String,
    /// Hosts that are asked without it.
    except: String,
}

impl Proxy {
    fn of_user() -> Self {
        let mut config = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
        if unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut config) }.is_err() {
            return Self::default();
        }
        let take = |text: PWSTR| {
            if text.is_null() {
                return String::new();
            }
            let copy = unsafe { text.to_string() }.unwrap_or_default();
            let _ = unsafe { GlobalFree(Some(HGLOBAL(text.0.cast()))) };
            copy
        };
        let script = take(config.lpszAutoConfigUrl);
        let (servers, except) = (take(config.lpszProxy), take(config.lpszProxyBypass));
        // What a script decides is not known here.
        if script.is_empty() {
            Self { servers, except }
        } else {
            Self::default()
        }
    }

    /// Whether it asks a host for Xuan, and also finds out where that is.
    fn is_for(&self, address: &Address) -> bool {
        let entries = |list: &str| {
            let entries = list.split([';', ' ', '\t', '\r', '\n']);
            let entries = entries.filter(|entry| !entry.is_empty());
            entries.map(str::to_owned).collect::<Vec<_>>()
        };
        let scheme = if address.is_secure { "https" } else { "http" };
        let is_server = |entry: &String| match entry.split_once('=') {
            Some((name, _)) => name.eq_ignore_ascii_case(scheme),
            None => true,
        };
        let is_excepted = |entry: &String| {
            let host = entry.rsplit("://").next().unwrap_or(entry);
            let host = host.split(':').next().unwrap_or(host);
            unsafe { PathMatchSpecW(&HSTRING::from(&address.host), &HSTRING::from(host)) }.as_bool()
        };
        entries(&self.servers).iter().any(is_server)
            && !entries(&self.except).iter().any(is_excepted)
    }
}

struct Handle(*mut c_void);

impl Handle {
    fn new(handle: *mut c_void) -> Result<Self> {
        if handle.is_null() {
            return Err(windows::core::Error::from_thread().into());
        }
        Ok(Self(handle))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// What a site has at an address.
enum Answer {
    /// Where it really is, and what.
    Found(Address, Vec<u8>),
    Nothing,
    /// It cannot tell now.
    Busy,
}

struct Session<'a> {
    handle: Handle,
    until: Instant,
    order: &'a Order,
    proxy: Proxy,
}

impl<'a> Session<'a> {
    fn open(order: &'a Order, patience: Duration) -> Result<Self> {
        unsafe {
            // Some sites do not answer programs that they do not know.
            let agent = w!("Mozilla/5.0 (Windows NT 10.0; Win64; x64)");
            let proxy = WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY;
            let handle = WinHttpOpen(agent, proxy, PCWSTR::null(), PCWSTR::null(), 0);
            let handle = Handle::new(handle)?;
            WinHttpSetTimeouts(handle.0, STEP, STEP, STEP, STEP)?;
            let _ = WinHttpSetOption(
                Some(handle.0),
                WINHTTP_OPTION_DECOMPRESSION,
                Some(
                    &(WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE)
                        .to_ne_bytes(),
                ),
            );
            Ok(Self {
                handle,
                until: Instant::now() + patience,
                order,
                proxy: Proxy::of_user(),
            })
        }
    }

    /// What is at an address, but not much more than the first `longest` bytes. Some sites only give
    /// an icon to who comes `from` their page. Fails if there is no connection.
    fn get(&self, mut address: Address, from: Option<&Address>, longest: usize) -> Result<Answer> {
        for _ in 0..=MOST_REDIRECTS {
            // Looking for a host is a request too.
            self.go_on()?;
            // Followed here and not by Windows, so that it leads nowhere it should not.
            if !self.proxy.is_for(&address) && leads_inside(&address) {
                return Ok(Answer::Nothing);
            }
            let request = self.send(&address, from)?;
            let next = match request.status()? {
                200 => {
                    let data = self.read(&request, longest)?;
                    return Ok(Answer::Found(address, data));
                }
                301..=303 | 307 | 308 => request.target().and_then(|to| address.join(&to)),
                429 | 500.. => return Ok(Answer::Busy),
                _ => None,
            };
            let Some(next) = next else {
                return Ok(Answer::Nothing);
            };
            address = next;
        }
        Ok(Answer::Nothing)
    }

    fn go_on(&self) -> Result<()> {
        if !self.order.is_wanted() {
            return Err("不再需要这张图片".into());
        }
        if Instant::now() > self.until {
            return Err("网站太久没有响应".into());
        }
        Ok(())
    }

    fn send(&self, address: &Address, from: Option<&Address>) -> Result<Request> {
        self.go_on()?;
        let from = from.map(|page| HSTRING::from(page.root() + "/"));
        let from = from
            .as_ref()
            .map_or(PCWSTR::null(), |from| PCWSTR(from.as_ptr()));
        unsafe {
            let host = HSTRING::from(&address.host);
            let connection = WinHttpConnect(self.handle.0, &host, address.port, 0);
            let connection = Handle::new(connection)?;
            let flags = if address.is_secure {
                WINHTTP_FLAG_SECURE
            } else {
                WINHTTP_OPEN_REQUEST_FLAGS(0)
            };
            let request = Handle::new(WinHttpOpenRequest(
                connection.0,
                w!("GET"),
                &HSTRING::from(&address.path),
                PCWSTR::null(),
                from,
                std::ptr::null(),
                flags,
            ))?;
            // The site learns nothing about the user, and gets no password of the network.
            let without = WINHTTP_DISABLE_COOKIES
                | WINHTTP_DISABLE_AUTHENTICATION
                | WINHTTP_DISABLE_REDIRECTS;
            WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_DISABLE_FEATURE,
                Some(&without.to_ne_bytes()),
            )?;
            // Some sites have nothing for programs that do not say what they want.
            let wanted: Vec<u16> = "Accept: text/html,image/*,*/*;q=0.8"
                .encode_utf16()
                .collect();
            WinHttpSendRequest(request.0, Some(&wanted), None, 0, 0, 0)?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;
            Ok(Request {
                handle: request,
                _connection: connection,
            })
        }
    }

    fn read(&self, request: &Request, longest: usize) -> Result<Vec<u8>> {
        const STEP: usize = 1 << 14;
        let mut data = Vec::new();
        loop {
            self.go_on()?;
            let length = data.len();
            data.resize(length + STEP, 0);
            let (place, mut count) = (data[length..].as_mut_ptr(), 0);
            unsafe { WinHttpReadData(request.handle.0, place.cast(), STEP as u32, &mut count)? };
            data.truncate(length + count as usize);
            if count == 0 || data.len() > longest {
                return Ok(data);
            }
        }
    }
}

struct Request {
    // Closed before the connection it belongs to.
    handle: Handle,
    _connection: Handle,
}

impl Request {
    fn status(&self) -> Result<u32> {
        let (mut status, mut length) = (0u32, size_of::<u32>() as u32);
        unsafe {
            WinHttpQueryHeaders(
                self.handle.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&raw mut status).cast()),
                &mut length,
                std::ptr::null_mut(),
            )?
        };
        Ok(status)
    }

    /// Where the site says that it is instead.
    fn target(&self) -> Option<String> {
        let mut target = vec![0u16; 4096];
        let mut length = size_of_val(target.as_slice()) as u32;
        unsafe {
            WinHttpQueryHeaders(
                self.handle.0,
                WINHTTP_QUERY_LOCATION,
                PCWSTR::null(),
                Some(target.as_mut_ptr().cast()),
                &mut length,
                std::ptr::null_mut(),
            )
            .ok()?
        };
        let units = length as usize / size_of::<u16>();
        Some(from_wide(target.get(..units)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_sites_on_the_web_are_asked() {
        let site = |link| site_of(link).unwrap_or_default();
        assert_eq!(site("https://github.com/a/b?token=c#d"), "github.com");
        assert_eq!(site(" www.Example.com "), "www.example.com");
        assert_eq!(
            site("http://user:word@example.com:8080?a"),
            "example.com:8080"
        );
        assert_eq!(site("https://例子.中国/路径"), "xn--fsqu00a.xn--fiqs8s");
        for link in [
            "ftp://example.com/a",
            "http://localhost:3000/",
            "http://nas/",
            "http://192.168.1.1/",
            "http://0x7f.1/",
            "http://2130706433/",
            "http://[::1]/",
            "https://printer.local",
            "https://user@",
            "https://example.com:port/",
            "https://.com",
            "https://",
        ] {
            assert_eq!(site_of(link), None, "{link}");
        }
    }

    #[test]
    fn names_that_lead_inside_are_noticed() {
        for address in [
            "10.1.2.3",
            "127.0.0.1",
            "169.254.1.1",
            "172.16.0.1",
            "192.168.1.1",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:192.168.1.1",
            "64:ff9b::a00:1",
        ] {
            assert!(is_inside(address.parse().unwrap()), "{address}");
        }
        // Some programs for proxies give addresses like the first one to all sites.
        for address in ["198.18.0.1", "140.82.112.3", "2606:4700::6810:1"] {
            assert!(!is_inside(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn a_proxy_is_for_some_addresses() {
        let is_for = |servers: &str, except: &str, link: &str| {
            let (servers, except) = (servers.to_owned(), except.to_owned());
            Proxy { servers, except }.is_for(&Address::parse(link).unwrap())
        };
        let (page, plain) = ("https://a.example.com/", "http://a.example.com/");
        assert!(!is_for("", "", page));
        assert!(is_for(
            "127.0.0.1:7890",
            "localhost;192.168.*;<local>",
            page
        ));
        assert!(is_for("http=one:80;https=two:80", "", page));
        assert!(is_for("http=one:80", "", plain) && !is_for("http=one:80", "", page));
        assert!(!is_for("socks=one:1080", "", page));
        for except in [
            "*.example.com",
            "b.com; A.example.com",
            "https://*.example.com:443",
        ] {
            assert!(!is_for("one:80", except, page), "{except}");
        }
        assert!(is_for("one:80", "example.com;*.example.org", page));
    }

    #[test]
    fn an_order_ends_with_the_interest() {
        let interest = Interest::default();
        let order = interest.order();
        assert!(order.is_wanted());
        interest.end();
        assert!(!order.is_wanted() && interest.order().is_wanted());
        // It does not even open a connection.
        let session = Session::open(&order, PATIENCE).unwrap();
        let address = Address::parse("https://a.example/").unwrap();
        assert!(session.get(address, None, 1).is_err());
    }

    #[test]
    fn addresses_on_a_page_are_joined_with_its_own() {
        let page = Address::parse("https://example.com/a/b?c").unwrap();
        let join = |target| {
            let address = page.join(target)?;
            Some(format!(
                "{} {} {}",
                address.host, address.port, address.path
            ))
        };
        let expect = |text: &str| Some(text.to_owned());
        assert_eq!(
            join("/icon.png?v=2"),
            expect("example.com 443 /icon.png?v=2")
        );
        assert_eq!(join("icon.png"), expect("example.com 443 /a/icon.png"));
        assert_eq!(
            join("//cdn.example.net/i"),
            expect("cdn.example.net 443 /i")
        );
        assert_eq!(join("https://example.org"), expect("example.org 443 /"));
        // Neither into the network of the user nor without encryption.
        assert_eq!(join("https://192.168.1.1/restart"), None);
        assert_eq!(join("http://example.com/icon.png"), None);
        assert_eq!(join("data:image/png;base64,AAAA"), None);
    }

    #[test]
    fn pictures_are_asked_for_with_encryption_where_a_browser_does_so() {
        let secured = |link| {
            let address = Address::parse(link).unwrap().secured();
            format!("{}{}", address.root(), address.path)
        };
        assert_eq!(secured("http://a.example/b?c"), "https://a.example/b?c");
        assert_eq!(secured("https://a.example/b"), "https://a.example/b");
        assert_eq!(secured("http://a.example:81/"), "http://a.example:81/");
        assert_eq!(secured("https://a.example:444/"), "https://a.example:444/");
    }

    /// Asks a real site: `cargo test real_picture -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn a_real_picture_is_loaded() {
        crate::win::initialize_com();
        let picture = "https://github.githubassets.com/favicons/favicon.png";
        let picture = std::env::var("PICTURE").unwrap_or(picture.into());
        let page = std::env::var("PAGE").unwrap_or_default();
        let start = Instant::now();
        let file = load_picture(&picture, &page, &Interest::default().order());
        let file = file.map(|file| (image::size_of(&file).unwrap(), file.len()));
        println!("{picture} {:?} {file:?}", start.elapsed());
    }

    /// Asks real sites: `cargo test real_sites -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_sites_have_icons() {
        crate::win::initialize_com();
        let links =
            std::env::var("LINKS").unwrap_or("https://github.com/a https://example.com".into());
        std::thread::scope(|scope| {
            for link in links.split(' ') {
                scope.spawn(move || {
                    crate::win::initialize_com();
                    let start = Instant::now();
                    let (icon, wait) = find(link, &Interest::default().order());
                    let time = start.elapsed();
                    if let (Some(file), Ok(folder)) = (&icon, std::env::var("SHOTS")) {
                        let site = site_of(link).unwrap().replace(':', "-");
                        std::fs::write(format!("{folder}/icon-{site}.png"), file).unwrap();
                    }
                    let icon = icon.map(|file| (image::size_of(&file).unwrap(), file.len()));
                    println!("{link} {time:?} {icon:?} for {} h", wait / HOUR);
                });
            }
        });
    }
}
