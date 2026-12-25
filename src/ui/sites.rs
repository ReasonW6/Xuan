//! Icons of the sites that links lead to.
//!
//! Each site is asked itself, so no service learns what was copied, and the site only learns that
//! someone wants its icon: the address of the page, which may contain secrets, is never sent.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::Win32::Networking::WinHttp::*;
use windows::Win32::UI::Shell::UrlCombineW;
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use super::canvas::{Bitmap, Canvas};
use super::html;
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

/// Asks the site of a link for its icon.
pub fn ask(link: &str) -> SiteIcon {
    // Tests do not go online.
    let found = if cfg!(test) { Ok(None) } else { find(link) };
    let (file, wait) = match found {
        Ok(Some(file)) => (Some(file), FOUND),
        Ok(None) => (None, NOT_FOUND),
        Err(_) => (None, NO_ANSWER),
    };
    SiteIcon {
        file,
        due: now_ms() + wait,
    }
}

/// Fails if the site does not answer.
fn find(link: &str) -> Result<Option<Vec<u8>>> {
    let Some(site) = Address::of_link(link) else {
        return Ok(None);
    };
    let session = Session::open()?;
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
    let usual = session.get(site.at("/favicon.ico"), None, LONGEST_ICON)?;
    if !usual.is_some_and(|(_, file)| take(&file))
        && let Some((page, text)) = session.get(site.at("/"), None, LONGEST_PAGE)?
    {
        let icons = html::icons(&String::from_utf8_lossy(&text), LENGTH);
        let addresses = icons.iter().filter_map(|icon| page.join(icon));
        for address in addresses.take(MOST_TRIES) {
            let answer = session.get(address, Some(&page), LONGEST_ICON);
            if let Ok(Some((_, file))) = answer
                && take(&file)
            {
                break;
            }
        }
    }
    Ok(best.map(|(_, file)| file))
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
        let link = link.trim();
        if link.contains("://") {
            Self::parse(link)
        } else {
            Self::parse(&format!("https://{link}"))
        }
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
        let host = host.trim_end_matches('.').to_lowercase();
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

struct Session {
    handle: Handle,
    until: Instant,
}

impl Session {
    fn open() -> Result<Self> {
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
                until: Instant::now() + PATIENCE,
            })
        }
    }

    /// What is at an address, but not much more than the first `longest` bytes, and where that
    /// really is. `None` if there is nothing. Some sites only give an icon to who comes `from`
    /// their page.
    fn get(
        &self,
        mut address: Address,
        from: Option<&Address>,
        longest: usize,
    ) -> Result<Option<(Address, Vec<u8>)>> {
        for _ in 0..=MOST_REDIRECTS {
            let request = self.send(&address, from)?;
            let next = match request.status()? {
                200 => {
                    let data = self.read(&request, longest)?;
                    return Ok(Some((address, data)));
                }
                301..=303 | 307 | 308 => request.target().and_then(|to| address.join(&to)),
                429 | 500.. => return Err("网站暂时没有响应".into()),
                _ => None,
            };
            // Followed here and not by Windows, so that it leads nowhere it should not.
            let Some(next) = next else {
                return Ok(None);
            };
            address = next;
        }
        Ok(None)
    }

    fn check_time(&self) -> Result<()> {
        if Instant::now() > self.until {
            return Err("网站太久没有响应".into());
        }
        Ok(())
    }

    fn send(&self, address: &Address, from: Option<&Address>) -> Result<Request> {
        self.check_time()?;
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
            self.check_time()?;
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
        assert_eq!(site("https://例子.中国/路径"), "例子.中国");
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
                    let icon = find(link);
                    let time = start.elapsed();
                    if let (Ok(Some(file)), Ok(folder)) = (&icon, std::env::var("SHOTS")) {
                        let site = site_of(link).unwrap().replace(':', "-");
                        std::fs::write(format!("{folder}/icon-{site}.png"), file).unwrap();
                    }
                    let icon = icon
                        .map(|file| file.map(|file| (image::size_of(&file).unwrap(), file.len())));
                    println!("{link} {time:?} {icon:?}");
                });
            }
        });
    }
}
