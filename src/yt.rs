//! YouTube as a source of sound, in the same queue as SoundCloud (`sc::Track::yt`).
//! Wired in, but not yet tried on a speaker (2026-11-25). Sound only — no video is
//! ever asked for.
//!
//! How the sound is got and how the user signs in follow Stream Tube
//! (github.com/Avaneesh-Inamdar/Stream-Tube-Desktop, MIT, © its authors), rewritten for
//! the speaker:
//!
//! * **The sound.** YouTube's player interface is asked the way its apps for Apple
//!   Vision and iPhone ask (`CLIENTS`). Their answer carries an HLS playlist, which needs
//!   neither the token YouTube now wants for plain file links (those are cut off after
//!   about a megabyte) nor any script to be run. The audio rendition of that playlist is
//!   read by the same HLS reader SoundCloud uses (`sc::hls`).
//! * **The account.** «Войти в YouTube» is the sign-in of YouTube's own TV app: a short
//!   code typed at google.com/device. No key of the user's own, no consent screen of
//!   ours. The price: these are Google's credentials, not soundya's — Google can switch
//!   them off, and its terms do not allow this use. The panel says so before signing in.
//!
//! Where the provider closes YouTube it goes the way SoundCloud does — through zapret,
//! with a profile of its own (`zapret::YOUTUBE`) — or through a proxy of its own (`via`).
//!
//! «Видео приостановлено. Продолжить?» is drawn by YouTube's page, and there is no page
//! here: what a long listen meets instead is a link that died, and the HLS reader then
//! asks for the playlist again and goes on from the same segment.

use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::sc::Kind;

use crate::sc::Track;

use serde_json::{json, Value};

/// «Понравившиеся» as a playlist id.
pub const LIKED: &str = "LL";
/// The addresses zapret has to touch for YouTube (see `zapret::hostlist`).
pub const DOMAINS: &str = "youtube.com,googlevideo.com,ytimg.com,youtubei.googleapis.com";

// ───────────────────────────── one of the sources ─────────────────────────────

static ON: AtomicBool = AtomicBool::new(false);
static ZAPRET: AtomicBool = AtomicBool::new(false);
/// YouTube's own proxy, "" for none.
static PROXY: Mutex<String> = Mutex::new(String::new());

/// The sign-in: the lasting key from the settings, and the hourly one made from it.
struct Auth {
    refresh: String,
    access: Option<(String, Instant)>,
    /// Google refused the lasting key (the user removed the access in their account).
    revoked: bool,
}

static AUTH: Mutex<Auth> = Mutex::new(Auth { refresh: String::new(), access: None, revoked: false });

/// `on`: «YouTube» is switched on in the settings. `refresh`: the saved sign-in, "" for
/// none. `proxy`: YouTube's own proxy, "" for none. `zapret`: its addresses go through
/// zapret as well (`Settings::youtube_through_zapret`).
pub fn configure((on, refresh, proxy, zapret): (bool, &str, &str, bool)) {
    ZAPRET.store(on && zapret, Ordering::Release);
    *PROXY.lock().unwrap() = proxy.trim().to_owned();
    set_on(on, refresh);
}

/// zapret is to cover YouTube's addresses.
pub fn through_zapret() -> bool {
    ZAPRET.load(Ordering::Acquire)
}

/// What YouTube is asked through: its own proxy when one is set, else `own` — the way
/// SoundCloud goes. A proxy that cannot be used is said so once and `own` is used.
pub fn via(own: &ureq::Agent) -> ureq::Agent {
    let proxy = PROXY.lock().unwrap().clone();
    if proxy.is_empty() {
        return own.clone();
    }
    let full = if proxy.contains("://") { proxy.clone() } else { format!("http://{proxy}") };
    match ureq::Proxy::new(&full) {
        Ok(p) => ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(30))
            .max_idle_connections_per_host(4)
            .resolver(crate::dns::Resolver::new())
            .proxy(p)
            .build(),
        Err(e) => {
            eprintln!("youtube: its proxy cannot be used ({e}); going the usual way");
            own.clone()
        }
    }
}

pub fn set_on(on: bool, refresh: &str) {
    ON.store(on, Ordering::Release);
    let mut a = AUTH.lock().unwrap();
    if a.refresh != refresh {
        *a = Auth { refresh: refresh.to_owned(), access: None, revoked: false };
    }
}

/// Switched on in the settings. (A pasted link plays either way.)
pub fn on() -> bool {
    ON.load(Ordering::Acquire)
}

/// The user's library is there to read: playlists, likes.
pub fn signed_in() -> bool {
    let a = AUTH.lock().unwrap();
    on() && !a.refresh.is_empty() && !a.revoked
}

/// The sign-in was taken back on Google's side: the panel offers to sign in again.
pub fn revoked() -> bool {
    AUTH.lock().unwrap().revoked
}

/// The number a video goes by wherever a SoundCloud track id does (likes on the page,
/// «what is playing», the prefetch slot). The page reads ids as JSON numbers, exact only
/// up to 2^53, so: 52 bits of a hash under a mark no SoundCloud id reaches.
pub fn id_of(video: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in video.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    MARK | (h & (MARK - 1))
}

const MARK: u64 = 1 << 52;

/// `id` is a video's (`id_of`), not a SoundCloud track's.
pub fn is_ours(id: u64) -> bool {
    id >> 52 == 1
}

pub fn watch_link(video: &str) -> String {
    format!("https://www.youtube.com/watch?v={video}")
}

pub fn playlist_link(id: &str) -> String {
    format!("https://www.youtube.com/playlist?list={id}")
}

/// A playlist id as the library and the page carry it, next to SoundCloud's numbers.
pub fn playlist_key(id: &str) -> String {
    format!("yt:{id}")
}

// ───────────────────────────── links ─────────────────────────────

/// What a pasted address points at.
#[derive(Debug, PartialEq, Clone)]
pub enum Link {
    Video(String),
    Playlist(String),
    /// A video opened inside a playlist: the playlist is played, starting from this video.
    VideoIn { video: String, playlist: String },
}

fn is_video_id(s: &str) -> bool {
    s.len() == 11 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_playlist_id(s: &str) -> bool {
    (2..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// youtube.com, music.youtube.com, youtu.be; watch, playlist, shorts, embed, live.
pub fn parse_link(s: &str) -> Option<Link> {
    let s = s.trim();
    if is_video_id(s) {
        return Some(Link::Video(s.to_owned()));
    }
    let rest = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")).unwrap_or(s);
    let (host, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").or_else(|| host.strip_prefix("m.")).unwrap_or(&host);
    let tail = tail.split('#').next().unwrap_or("");
    let (path, query) = tail.split_once('?').unwrap_or((tail, ""));
    let param = |k: &str| query.split('&').filter_map(|p| p.split_once('=')).find(|(n, _)| *n == k).map(|(_, v)| v.to_owned());
    let mut video = match host {
        "youtu.be" => Some(path.split('/').next().unwrap_or("").to_owned()),
        "youtube.com" | "music.youtube.com" | "youtube-nocookie.com" => {
            let mut parts = path.split('/');
            match parts.next().unwrap_or("") {
                "shorts" | "embed" | "live" | "v" => parts.next().map(str::to_owned),
                _ => param("v"),
            }
        }
        _ => return None,
    };
    video = video.filter(|v| is_video_id(v));
    let playlist = param("list").filter(|p| is_playlist_id(p));
    match (video, playlist) {
        (Some(video), Some(playlist)) => Some(Link::VideoIn { video, playlist }),
        (Some(video), None) => Some(Link::Video(video)),
        (None, Some(playlist)) => Some(Link::Playlist(playlist)),
        (None, None) => None,
    }
}

// ───────────────────────────── asking for the sound ─────────────────────────────

/// One way of introducing ourselves to YouTube's player interface. This table is the
/// thing that goes stale: when YouTube stops answering one of these, it is edited here.
pub struct Client {
    pub name: &'static str,
    /// X-YouTube-Client-Name.
    pub number: &'static str,
    pub version: &'static str,
    pub agent: &'static str,
    /// The rest of `context.client`, as JSON.
    pub extra: &'static str,
    /// Asked with the anonymous visitor id (`visitor`). The iPhone app is the other way
    /// round: with an id it is often left without the playlist, so it asks as a new visitor.
    pub visitor: bool,
}

/// The apps whose answer carries an HLS playlist that plays without a token.
pub const CLIENTS: &[Client] = &[
    Client {
        name: "VISIONOS",
        number: "101",
        version: "1.02",
        agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15",
        extra: r#"{"deviceMake":"Apple","deviceModel":"RealityDevice17,1","osName":"visionOS","osVersion":"26.5.23O471"}"#,
        visitor: true,
    },
    Client {
        name: "IOS",
        number: "5",
        version: "20.10.4",
        agent: "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
        extra: r#"{"deviceMake":"Apple","deviceModel":"iPhone16,2","osName":"iPhone","osVersion":"18.3.2.22D82"}"#,
        visitor: false,
    },
];

const WEB_VERSION: &str = "2.20251120.01.00";
const PLAYER: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";

/// The body of a player request.
pub fn body(c: &Client, video: &str, visitor: &str) -> Value {
    let mut client: Value = serde_json::from_str(c.extra).unwrap_or_else(|_| json!({}));
    client["clientName"] = json!(c.name);
    client["clientVersion"] = json!(c.version);
    client["userAgent"] = json!(c.agent);
    client["hl"] = json!("en");
    client["gl"] = json!("US");
    if !visitor.is_empty() {
        client["visitorData"] = json!(visitor);
    }
    json!({ "context": { "client": client }, "videoId": video, "contentCheckOk": true, "racyCheckOk": true })
}

/// Why there is no sound.
#[derive(Debug, PartialEq, Clone)]
pub enum Refusal {
    /// «Sign in to confirm you're not a bot»: this app is not believed from this address.
    Bot,
    /// The video itself wants an account (age, members only).
    SignIn(String),
    /// Removed, private, blocked in the country, a stream that has not started.
    Unavailable(String),
    /// It answered, but with no playlist we can play.
    NoSound,
    /// Not the answer we know how to read: YouTube has changed something.
    Malformed,
}

fn number(v: &Value) -> u64 {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0)
}

/// Reads a player answer: the address of the HLS master playlist.
pub fn read_player(v: &Value) -> Result<String, Refusal> {
    let status = v["playabilityStatus"]["status"].as_str().ok_or(Refusal::Malformed)?;
    let reason = v["playabilityStatus"]["reason"].as_str().unwrap_or(status).to_owned();
    match status {
        "OK" => {}
        "LOGIN_REQUIRED" if reason.to_ascii_lowercase().contains("bot") => return Err(Refusal::Bot),
        "LOGIN_REQUIRED" | "AGE_VERIFICATION_REQUIRED" | "AGE_CHECK_REQUIRED" => return Err(Refusal::SignIn(reason)),
        _ => return Err(Refusal::Unavailable(reason)),
    }
    if !v["streamingData"].is_object() {
        return Err(Refusal::Malformed);
    }
    v["streamingData"]["hlsManifestUrl"].as_str().filter(|u| u.starts_with("https://")).map(str::to_owned).ok_or(Refusal::NoSound)
}

/// `KEY=value` or `KEY="value"` of a playlist line.
fn attr<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let at = line.match_indices(key).find(|(i, _)| line[i + key.len()..].starts_with('=') && (*i == 0 || matches!(line.as_bytes()[i - 1], b',' | b':')))?.0;
    let rest = &line[at + key.len() + 1..];
    match rest.strip_prefix('"') {
        Some(q) => q.split('"').next(),
        None => rest.split(',').next(),
    }
}

/// What to play of an HLS master playlist: the sound alone, and whether that is all it
/// is (false: a picture comes with it, and the sound has to be taken out of the stream).
///
/// Of the audio renditions: the original language rather than a dub, then the best group
/// (YouTube lists them from poor to good). A master with none has the sound inside its
/// variants — then the lightest one, so that as little picture as possible is downloaded.
pub fn pick_audio(master: &str) -> Option<(String, bool)> {
    let mut best: Option<(bool, usize, &str)> = None;
    for (n, line) in master.lines().map(str::trim).filter(|l| l.starts_with("#EXT-X-MEDIA") && l.contains("TYPE=AUDIO")).enumerate() {
        let Some(url) = attr(line, "URI").filter(|u| u.starts_with("https://")) else { continue };
        let name = attr(line, "NAME").unwrap_or("").to_ascii_lowercase();
        // One language only: all of them are «the original».
        let original = name.contains("original") || attr(line, "DEFAULT") == Some("YES") || !master.contains("dubbed");
        if best.is_none_or(|(o, k, _)| (original, n) > (o, k)) {
            best = Some((original, n, url));
        }
    }
    if let Some((_, _, url)) = best {
        return Some((url.to_owned(), true));
    }
    let mut lines = master.lines().map(str::trim);
    let mut light: Option<(u64, &str)> = None;
    while let Some(line) = lines.next() {
        if !line.starts_with("#EXT-X-STREAM-INF") {
            continue;
        }
        let Some(url) = lines.next().filter(|u| u.starts_with("https://")) else { continue };
        let rate = attr(line, "BANDWIDTH").and_then(|b| b.parse().ok()).unwrap_or(u64::MAX);
        if light.is_none_or(|(r, _)| rate < r) {
            light = Some((rate, url));
        }
    }
    light.map(|(_, url)| (url.to_owned(), false))
}

/// What to do after a refusal.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Step {
    /// Introduce ourselves another way.
    Next,
    /// This track is not to be had: on to the next one in the queue.
    Skip,
    /// Nothing here will help until the user does something (signs in, waits): say so, stop asking.
    Ask,
}

/// `left`: apps not tried yet for this video.
pub fn step(refusal: &Refusal, left: usize) -> Step {
    match refusal {
        // Not believed at all: asking on for every track of the queue only makes it worse.
        Refusal::Bot if left == 0 => Step::Ask,
        Refusal::Bot | Refusal::NoSound | Refusal::Malformed if left > 0 => Step::Next,
        // The apps differ in what they are shown (the iPhone one plays what is made for kids).
        Refusal::Unavailable(_) if left > 0 => Step::Next,
        _ => Step::Skip,
    }
}

/// «YouTube: работает / просит вход / сломано» for the panel.
#[derive(Debug, PartialEq, Clone, Default)]
pub enum Health {
    #[default]
    Unknown,
    Works,
    WantsSignIn,
    Broken,
}

/// Counts what happened to whole videos (after every app was tried).
#[derive(Default)]
pub struct Watch {
    pub health: Health,
    strange: u32,
}

impl Watch {
    pub fn played(&mut self) {
        self.strange = 0;
        self.health = Health::Works;
    }

    /// One removed video says nothing; three answers in a row we cannot read do.
    pub fn refused(&mut self, last: &Refusal) {
        match last {
            Refusal::Bot => self.health = Health::WantsSignIn,
            Refusal::Malformed | Refusal::NoSound => {
                self.strange += 1;
                if self.strange >= 3 {
                    self.health = Health::Broken;
                }
            }
            Refusal::SignIn(_) | Refusal::Unavailable(_) => {}
        }
    }
}

static WATCH: Mutex<Watch> = Mutex::new(Watch { health: Health::Unknown, strange: 0 });

/// For the panel: "unknown", "works", "signin", "broken".
pub fn health() -> &'static str {
    match WATCH.lock().unwrap().health {
        Health::Unknown => "unknown",
        Health::Works => "works",
        Health::WantsSignIn => "signin",
        Health::Broken => "broken",
    }
}

/// How an error that no repeating will mend begins: the player skips the track at once.
pub const REFUSED: &str = "youtube refused";

/// A refusal in words for the page and the log.
pub fn explain(r: &Refusal) -> String {
    match r {
        Refusal::Bot => "YouTube не верит, что это не робот: с этого адреса звук сейчас не отдаётся".into(),
        Refusal::SignIn(why) => format!("видео открывается только со входом в аккаунт ({why})"),
        Refusal::Unavailable(why) => format!("видео недоступно ({why})"),
        Refusal::NoSound => "YouTube не дал звука, который умеет колонка".into(),
        Refusal::Malformed => "YouTube ответил не так, как раньше: нужна новая версия soundya".into(),
    }
}

// ───────────────────────────── the sound out of a transport stream ─────────────────────────────

/// HLS segments of YouTube may come as MPEG transport stream (188-byte packets, the
/// picture and the sound interleaved). This takes the AAC sound out of it, as the plain
/// ADTS stream the player decodes; everything else in the stream is passed over.
pub struct TsAudio<R: Read> {
    inner: R,
    /// The packet id of the programme's map, then of its AAC stream, once known.
    map: Option<u16>,
    sound: Option<u16>,
    out: Vec<u8>,
    pos: usize,
}

const PACKET: usize = 188;

impl<R: Read> TsAudio<R> {
    pub fn new(inner: R) -> Self {
        TsAudio { inner, map: None, sound: None, out: Vec::new(), pos: 0 }
    }

    /// One packet: false at the end of the stream.
    fn packet(&mut self) -> io::Result<bool> {
        let mut p = [0u8; PACKET];
        let mut have = 0;
        while have < PACKET {
            match self.inner.read(&mut p[have..])? {
                0 if have == 0 => return Ok(false),
                0 => return Err(io::Error::other("youtube: the stream ends in the middle of a packet")),
                n => have += n,
            }
        }
        if p[0] != 0x47 {
            return Err(io::Error::other("youtube: not a transport stream any more"));
        }
        let id = u16::from(p[1] & 0x1f) << 8 | u16::from(p[2]);
        let starts = p[1] & 0x40 != 0;
        let kind = p[3] >> 4 & 3;
        if kind & 1 == 0 {
            return Ok(true); // no payload
        }
        let at = if kind & 2 != 0 { 5 + usize::from(p[4]) } else { 4 };
        let Some(data) = p.get(at..) else { return Ok(true) };
        if id == 0 && starts {
            self.map = self.map.or_else(|| first_map(data));
        } else if Some(id) == self.map && starts {
            self.sound = self.sound.or_else(|| aac_stream(data));
        } else if Some(id) == self.sound {
            // A packet that starts a frame group carries a header before the sound.
            let from = if starts { data.get(8).map(|n| 9 + usize::from(*n)).filter(|_| data.starts_with(&[0, 0, 1])).unwrap_or(0) } else { 0 };
            self.out.extend_from_slice(data.get(from..).unwrap_or(&[]));
        }
        Ok(true)
    }
}

/// The table that starts after the «pointer» byte of a packet.
fn table(data: &[u8]) -> Option<&[u8]> {
    data.get(1 + usize::from(*data.first()?)..)
}

/// The packet id of the first programme's map (the programme table).
fn first_map(data: &[u8]) -> Option<u16> {
    let t = table(data)?;
    let end = (3 + (usize::from(*t.get(1)? & 0x0f) << 8 | usize::from(*t.get(2)?))).min(t.len()).checked_sub(4)?;
    t.get(8..end)?.chunks_exact(4).find(|e| e[0] != 0 || e[1] != 0).map(|e| u16::from(e[2] & 0x1f) << 8 | u16::from(e[3]))
}

/// The packet id of the AAC (ADTS) stream in a programme's map.
fn aac_stream(data: &[u8]) -> Option<u16> {
    let t = table(data)?;
    let end = (3 + (usize::from(*t.get(1)? & 0x0f) << 8 | usize::from(*t.get(2)?))).min(t.len()).checked_sub(4)?;
    let mut at = 12 + (usize::from(*t.get(10)? & 0x0f) << 8 | usize::from(*t.get(11)?));
    while at + 5 <= end {
        let e = &t[at..];
        if e[0] == 0x0f {
            return Some(u16::from(e[1] & 0x1f) << 8 | u16::from(e[2]));
        }
        at += 5 + (usize::from(e[3] & 0x0f) << 8 | usize::from(e[4]));
    }
    None
}

impl<R: Read> Read for TsAudio<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.out.len() {
            self.out.clear();
            self.pos = 0;
            if !self.packet()? {
                return Ok(0);
            }
        }
        let n = buf.len().min(self.out.len() - self.pos);
        buf[..n].copy_from_slice(&self.out[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// What a stream is, by how it begins.
pub fn sniff(head: &[u8]) -> Option<Kind> {
    if head.len() > PACKET && head[0] == 0x47 && head[PACKET] == 0x47 {
        return None; // a transport stream: the sound has to be taken out first
    }
    // «Packed audio»: ADTS frames, with a tag in front of each segment.
    if head.starts_with(b"ID3") || (head.len() > 1 && head[0] == 0xff && head[1] & 0xf0 == 0xf0) {
        return Some(Kind::Adts);
    }
    Some(Kind::Mp4)
}

// ───────────────────────────── the real network ─────────────────────────────

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A JSON request; an answer with an error status is still an answer (Google explains itself in it).
fn post(agent: &ureq::Agent, url: &str, body: &Value, headers: &[(&str, &str)]) -> Result<(u16, Value), String> {
    let mut req = agent.post(url).timeout(Duration::from_secs(20));
    for (k, v) in headers {
        req = req.set(k, v);
    }
    match req.send_json(body.clone()) {
        Ok(r) => Ok((r.status(), r.into_json().map_err(|e| e.to_string())?)),
        Err(ureq::Error::Status(code, r)) => Ok((code, r.into_json().unwrap_or(Value::Null))),
        Err(e) => Err(e.to_string()),
    }
}

/// The anonymous visitor id: a player request that carries one is far less often answered
/// «подтвердите, что вы не робот». Kept for six hours.
static VISITOR: Mutex<Option<(String, Instant)>> = Mutex::new(None);

fn visitor(agent: &ureq::Agent) -> String {
    if let Some((v, at)) = VISITOR.lock().unwrap().clone() {
        if at.elapsed() < Duration::from_secs(6 * 3600) {
            return v;
        }
    }
    let ask = json!({ "context": { "client": { "clientName": "WEB", "clientVersion": WEB_VERSION, "hl": "en", "gl": "US" } } });
    let got = post(agent, "https://www.youtube.com/youtubei/v1/visitor_id?prettyPrint=false", &ask, &[]).ok();
    let id = got.and_then(|(_, v)| v["responseContext"]["visitorData"].as_str().map(str::to_owned)).unwrap_or_default();
    if !id.is_empty() {
        *VISITOR.lock().unwrap() = Some((id.clone(), Instant::now()));
    }
    id
}

/// One player request. Err is for the network; a refusal is an Ok answer (`read_player`).
pub fn ask(agent: &ureq::Agent, c: &Client, video: &str) -> Result<Value, String> {
    let id = if c.visitor { visitor(agent) } else { String::new() };
    let mut headers = vec![("User-Agent", c.agent), ("X-YouTube-Client-Name", c.number), ("X-YouTube-Client-Version", c.version), ("Origin", "https://www.youtube.com")];
    if !id.is_empty() {
        headers.push(("X-Goog-Visitor-Id", &id));
    }
    post(agent, PLAYER, &body(c, video, &id), &headers).map(|(_, v)| v)
}

/// The sound of a video — the address of its HLS media playlist, and whether it is the
/// sound alone: every app in turn, as `step` says.
pub fn resolve(agent: &ureq::Agent, video: &str) -> Result<(String, bool), Refusal> {
    let mut last = Refusal::Malformed;
    for (i, c) in CLIENTS.iter().enumerate() {
        // The iPhone app asks as a new visitor every time, and some visitors get no playlist.
        let tries = if c.visitor { 1 } else { 3 };
        let mut answer = Err(Refusal::Malformed);
        for _ in 0..tries {
            answer = match ask(agent, c, video) {
                Ok(v) => {
                    let got = read_player(&v);
                    if got == Err(Refusal::NoSound) {
                        // What it offered instead, for the log: this is how a change on YouTube's side is first seen.
                        let offered: Vec<&str> = v["streamingData"].as_object().map(|m| m.keys().map(String::as_str).collect()).unwrap_or_default();
                        eprintln!("youtube: {}: no HLS playlist in the answer; it has {offered:?}", c.name);
                    }
                    got
                }
                Err(e) => {
                    eprintln!("youtube: {}: {e}", c.name);
                    Err(Refusal::Malformed)
                }
            };
            if answer != Err(Refusal::NoSound) {
                break;
            }
        }
        let found = answer.and_then(|master| {
            let text = match agent.get(&master).set("User-Agent", c.agent).timeout(Duration::from_secs(20)).call() {
                Ok(r) => r.into_string().unwrap_or_default(),
                Err(e) => {
                    eprintln!("youtube: {}: the master playlist did not come from {}: {}", c.name, host_of(&master), e.to_string().chars().rev().take(120).collect::<String>().chars().rev().collect::<String>());
                    return Err(Refusal::NoSound);
                }
            };
            pick_audio(&text).ok_or_else(|| {
                eprintln!("youtube: {}: nothing to play in a master playlist of {} lines", c.name, text.lines().count());
                Refusal::NoSound
            })
        });
        match found {
            Ok(sound) => return Ok(sound),
            Err(refusal) => {
                eprintln!("youtube: {}: {refusal:?}", c.name);
                let next = step(&refusal, CLIENTS.len() - 1 - i);
                last = refusal;
                if next != Step::Next {
                    break;
                }
            }
        }
    }
    Err(last)
}

/// The second server YouTube names in a link to the sound, for when the first cannot be
/// reached: the same address on `…sn-<second>.googlevideo.com`. The first is usually a
/// cache inside the provider's network — and some providers' caches do not answer at all
/// (a Station Lite on Dom.ru, 2026-11-25: neither the speaker nor a Mac beside it got a
/// connection, with or without zapret; the second server answered at once).
pub fn second_server(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    let (label, tail) = host.split_once("---")?;
    let first = tail.strip_suffix(".googlevideo.com")?;
    // «/mn/first%2Csecond/» in the path, or «mn=first%2Csecond» in the query.
    let at = path.find("/mn/").map(|i| i + 4).or_else(|| path.find("mn=").map(|i| i + 3))?;
    let list = path[at..].split(['/', '&']).next()?.replace("%2C", ",").replace("%2c", ",");
    let second = list.split(',').find(|n| *n != first && !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))?;
    Some(format!("https://{label}---{second}.googlevideo.com/{path}"))
}

fn or_second(url: &str) -> String {
    second_server(url).unwrap_or_else(|| url.to_owned())
}

/// First servers that did not answer, and when that was seen: for half an hour their
/// links go to the second server straight away, without waiting for the first to fail.
static DEAD: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

fn host_of(url: &str) -> &str {
    url.split('/').nth(2).unwrap_or("")
}

/// Which way the segments of this playlist are to be fetched: None is «as written».
/// Decided by one small request to the first segment's server.
fn way(agent: &ureq::Agent, playlist: &str) -> Option<crate::sc::Way> {
    let text = agent.get(playlist).timeout(Duration::from_secs(15)).call().ok()?.into_string().ok()?;
    let segment = crate::sc::parse_m3u8(playlist, &text).ok()?.into_iter().last()?;
    let host = host_of(&segment).to_owned();
    second_server(&segment)?;
    {
        let mut dead = DEAD.lock().unwrap();
        dead.retain(|(_, at)| at.elapsed() < Duration::from_secs(1800));
        if dead.iter().any(|(h, _)| *h == host) {
            return Some(or_second);
        }
    }
    // Any answer at all means the server is there (it may well refuse a request this small).
    match agent.get(&segment).set("Range", "bytes=0-0").timeout(Duration::from_secs(5)).call() {
        Ok(_) | Err(ureq::Error::Status(..)) => None,
        Err(e) => {
            eprintln!("youtube: {host} does not answer ({e}); its second server from now on");
            DEAD.lock().unwrap().push((host, Instant::now()));
            Some(or_second)
        }
    }
}

/// The bytes already read to see what the stream is, then the rest of it.
struct Began<R: Read> {
    head: io::Cursor<Vec<u8>>,
    rest: R,
}

impl<R: Read> Read for Began<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.head.read(buf)? {
            0 => self.rest.read(buf),
            n => Ok(n),
        }
    }
}

/// The sound of a video as the player takes it, from the segment holding `start_ms`;
/// also what it is and where it really starts (ms).
pub fn open(agent: &ureq::Agent, video: &str, start_ms: u64) -> Result<(Box<dyn Read + Send + Sync>, Kind, u64), String> {
    let (playlist, _alone) = resolve(agent, video).map_err(|r| {
        WATCH.lock().unwrap().refused(&r);
        format!("{REFUSED}: {}", explain(&r))
    })?;
    // The links in a playlist die in a few hours: a long mix asks for the playlist again.
    let again: crate::sc::Refresh = {
        let (agent, video) = (agent.clone(), video.to_owned());
        Arc::new(move || resolve(&agent, &video).ok().map(|(url, _)| url))
    };
    let way = way(agent, &playlist);
    let (mut stream, started) = crate::sc::hls(agent.clone(), &playlist, again, start_ms, way).map_err(|e| format!("youtube: {e}"))?;
    let mut head = vec![0u8; 2 * PACKET];
    let mut have = 0;
    while have < head.len() {
        match stream.read(&mut head[have..]).map_err(|e| format!("youtube: {e}"))? {
            0 => break,
            n => have += n,
        }
    }
    head.truncate(have);
    if head.is_empty() {
        return Err("youtube: в плейлисте нет звука".into());
    }
    WATCH.lock().unwrap().played();
    let kind = sniff(&head);
    let whole = Began { head: io::Cursor::new(head), rest: stream };
    eprintln!("stream: youtube hls, {}", kind.map_or("transport stream", Kind::extension));
    let (reader, kind): (Box<dyn Read + Send + Sync>, Kind) = match kind {
        Some(k) => (Box::new(whole), k),
        None => (Box::new(TsAudio::new(whole)), Kind::Adts),
    };
    Ok((Box::new(crate::buffer::Buffered::new(reader)), kind, started))
}

/// The whole way to the sound of one video, a line per step: for «soundya ytcheck» and
/// for a report. Nothing here is played or kept.
pub fn check(agent: &ureq::Agent, video: &str) -> Vec<String> {
    let mut out = Vec::new();
    let took = |t: Instant| format!("{} мс", t.elapsed().as_millis());
    let short = |e: String| e.chars().rev().take(110).collect::<String>().chars().rev().collect::<String>();
    let mut master = None;
    for c in CLIENTS {
        let t = Instant::now();
        match ask(agent, c, video) {
            Ok(v) => {
                let offered: Vec<&str> = v["streamingData"].as_object().map(|m| m.keys().map(String::as_str).collect()).unwrap_or_default();
                out.push(format!("{}: {:?} за {}; в ответе {offered:?}", c.name, read_player(&v).map(|u| host_of(&u).to_owned()), took(t)));
                if master.is_none() {
                    master = read_player(&v).ok().map(|u| (u, c.agent));
                }
            }
            Err(e) => out.push(format!("{}: нет ответа за {}: {}", c.name, took(t), short(e))),
        }
    }
    let Some((master, as_app)) = master else {
        out.push("плейлиста нет ни от одного приложения".into());
        return out;
    };
    let t = Instant::now();
    let text = match agent.get(&master).set("User-Agent", as_app).timeout(Duration::from_secs(20)).call() {
        Ok(r) => r.into_string().unwrap_or_default(),
        Err(e) => {
            out.push(format!("главный плейлист с {}: не пришёл за {}: {}", host_of(&master), took(t), short(e.to_string())));
            return out;
        }
    };
    out.push(format!("главный плейлист с {}: {} строк за {}", host_of(&master), text.lines().count(), took(t)));
    let Some((playlist, alone)) = pick_audio(&text) else {
        out.push("в главном плейлисте нет звука".into());
        return out;
    };
    let t = Instant::now();
    let segments = match agent.get(&playlist).timeout(Duration::from_secs(20)).call().map_err(|e| e.to_string()).and_then(|r| r.into_string().map_err(|e| e.to_string())) {
        Ok(text) => crate::sc::parse_m3u8(&playlist, &text).unwrap_or_default(),
        Err(e) => {
            out.push(format!("плейлист звука с {}: не пришёл за {}: {}", host_of(&playlist), took(t), short(e)));
            return out;
        }
    };
    out.push(format!("плейлист звука с {} ({}): {} кусков за {}", host_of(&playlist), if alone { "звук отдельно" } else { "звук внутри видео" }, segments.len(), took(t)));
    let Some(first) = segments.first() else { return out };
    let mut ways = vec![("первый сервер", first.clone())];
    if let Some(second) = second_server(first) {
        ways.push(("второй сервер", second));
    }
    for (name, url) in ways {
        let t = Instant::now();
        let mut start = vec![0u8; 2 * PACKET];
        let got = agent.get(&url).set("Range", "bytes=0-4095").timeout(Duration::from_secs(15)).call().map_err(|e| e.to_string()).map(|r| {
            let code = r.status();
            let mut have = 0;
            let mut body = r.into_reader();
            while have < start.len() {
                match body.read(&mut start[have..]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => have += n,
                }
            }
            (code, have)
        });
        out.push(match got {
            Ok((code, n)) => format!("{name} {}: HTTP {code}, {n} байт за {}, это {}", host_of(&url), took(t), match sniff(&start[..n]) {
                None => "транспортный поток".to_owned(),
                Some(k) => k.extension().to_owned(),
            }),
            Err(e) => format!("{name} {}: не ответил за {}: {}", host_of(&url), took(t), short(e)),
        });
    }
    out
}

/// The title, the channel and the length out of a player answer.
pub fn read_details(v: &Value, video: &str) -> Option<Track> {
    let d = &v["videoDetails"];
    let title = d["title"].as_str().filter(|t| !t.is_empty())?;
    let author = d["author"].as_str().unwrap_or_default();
    Some(Track::youtube(video, title, author.strip_suffix(" - Topic").unwrap_or(author), Some(number(&d["lengthSeconds"]) * 1000)))
}

/// One video by its id, as a track for the queue (a pasted link).
pub fn video(agent: &ureq::Agent, id: &str) -> Result<Track, String> {
    let mut why = "YouTube не ответил".to_owned();
    for c in CLIENTS {
        match ask(agent, c, id) {
            Ok(v) => {
                if let Some(t) = read_details(&v, id) {
                    return Ok(t);
                }
                if let Err(r) = read_player(&v) {
                    why = explain(&r);
                }
            }
            Err(e) => why = format!("нет связи с YouTube ({e})"),
        }
    }
    Err(why)
}

// ───────────────────────────── the account ─────────────────────────────

// The OAuth client of YouTube's own app for TVs (public: it is in the app). See the top
// of this file for what using it means.
const TV_ID: &str = "861556708454-d6dlm3lh05idd8npek18k6be8ba3oc68.apps.googleusercontent.com";
const TV_SECRET: &str = "SboVhoG9s0rNafixCSGGKXAT";
const TV_SCOPE: &str = "http://gdata.youtube.com https://www.googleapis.com/auth/youtube-paid-content";
const TV_VERSION: &str = "7.20251120.13.00";
const TV_AGENT: &str = "Mozilla/5.0 (ChromiumStylePlatform) Cobalt/25.lts.30.1034943-gold (unlike Gecko), Unknown_TV_Unknown_0/Unknown (Unknown, Unknown)";
const TOKEN: &str = "https://www.youtube.com/o/oauth2/token";

/// The sign-in in progress, for the panel: `{code, url}` while the user is typing the
/// code, `{error}` when it did not work out, null otherwise.
static LOGIN: Mutex<Value> = Mutex::new(Value::Null);

pub fn login() -> Value {
    LOGIN.lock().unwrap().clone()
}

pub fn set_login(state: Value) {
    *LOGIN.lock().unwrap() = state;
}

/// The code the user types at `url`, and what the speaker asks Google with meanwhile.
#[derive(Debug, PartialEq, Clone)]
pub struct Code {
    pub device: String,
    pub user: String,
    pub url: String,
    /// Seconds between two questions, and until the code is no good.
    pub every: u64,
    pub lasts: u64,
}

pub fn read_code(v: &Value) -> Option<Code> {
    Some(Code {
        device: v["device_code"].as_str()?.to_owned(),
        user: v["user_code"].as_str()?.to_owned(),
        url: v["verification_url"].as_str().filter(|u| u.starts_with("https://")).unwrap_or("https://www.google.com/device").to_owned(),
        every: v["interval"].as_u64().unwrap_or(5).clamp(2, 30),
        lasts: v["expires_in"].as_u64().unwrap_or(1800).min(3600),
    })
}

/// «Войти в YouTube», step one: a code to type at google.com/device.
pub fn start_login(agent: &ureq::Agent) -> Result<Code, String> {
    // An id for this sign-in only; nothing of the speaker or the user is in it.
    let device: String = crate::sha256::hex(&crate::sha256::sha256(format!("{}{:?}", unix_now(), Instant::now()).as_bytes())).chars().take(32).collect();
    let ask = json!({ "client_id": TV_ID, "scope": TV_SCOPE, "device_id": device, "device_model": "ytlr::" });
    let (_, v) = post(agent, "https://www.youtube.com/o/oauth2/device/code", &ask, &[("User-Agent", TV_AGENT)])?;
    read_code(&v).ok_or_else(|| "Google не выдал код для входа".into())
}

/// What Google says while the user is typing the code.
#[derive(Debug, PartialEq, Clone)]
pub enum Poll {
    Waiting,
    /// Asked too often: wait longer between questions.
    Slower,
    /// Signed in: the lasting key to save.
    Done(String),
    Failed(String),
}

pub fn read_poll(v: &Value) -> Poll {
    match v["error"].as_str() {
        Some("authorization_pending") => Poll::Waiting,
        Some("slow_down") => Poll::Slower,
        Some("expired_token") => Poll::Failed("код устарел — нажмите «Войти в YouTube» ещё раз".into()),
        Some("access_denied") => Poll::Failed("вход отменён".into()),
        Some(e) => Poll::Failed(format!("Google отказал: {e}")),
        None => match v["refresh_token"].as_str().filter(|t| !t.is_empty()) {
            Some(t) => Poll::Done(t.to_owned()),
            None => Poll::Failed("Google не выдал постоянный вход".into()),
        },
    }
}

/// Step two, asked every `Code::every` seconds.
pub fn poll_login(agent: &ureq::Agent, code: &Code) -> Poll {
    let ask = json!({ "client_id": TV_ID, "client_secret": TV_SECRET, "code": code.device, "grant_type": "http://oauth.net/grant_type/device/1.0" });
    match post(agent, TOKEN, &ask, &[("User-Agent", TV_AGENT)]) {
        Ok((_, v)) => read_poll(&v),
        // The network hiccuped: the code is still good.
        Err(_) => Poll::Waiting,
    }
}

/// The hourly key, made from the lasting one when the last is used up.
fn access(agent: &ureq::Agent) -> Result<String, String> {
    let refresh = {
        let a = AUTH.lock().unwrap();
        if let Some((t, until)) = &a.access {
            if Instant::now() < *until {
                return Ok(t.clone());
            }
        }
        if a.refresh.is_empty() || a.revoked {
            return Err("не выполнен вход в YouTube".into());
        }
        a.refresh.clone()
    };
    let ask = json!({ "client_id": TV_ID, "client_secret": TV_SECRET, "refresh_token": refresh, "grant_type": "refresh_token" });
    let (status, v) = post(agent, TOKEN, &ask, &[("User-Agent", TV_AGENT)])?;
    let mut a = AUTH.lock().unwrap();
    match v["access_token"].as_str() {
        Some(t) => {
            let ttl = v["expires_in"].as_u64().unwrap_or(3600).saturating_sub(120);
            a.access = Some((t.to_owned(), Instant::now() + Duration::from_secs(ttl)));
            Ok(t.to_owned())
        }
        // Taken back in the Google account («Сторонние приложения»).
        None if status == 400 || status == 401 => {
            a.revoked = true;
            Err("вход в YouTube отозван — войдите заново".into())
        }
        None => Err(format!("Google не выдал ключ доступа (ответ {status})")),
    }
}

/// A call as the signed-in TV app.
fn tv(agent: &ureq::Agent, what: &str, mut body: Value) -> Result<Value, String> {
    let token = access(agent)?;
    body["context"] = json!({ "client": { "clientName": "TVHTML5", "clientVersion": TV_VERSION, "hl": "ru", "gl": "US" } });
    let (status, v) = post(
        agent,
        &format!("https://www.youtube.com/youtubei/v1/{what}?prettyPrint=false"),
        &body,
        &[("User-Agent", TV_AGENT), ("Authorization", &format!("Bearer {token}")), ("X-YouTube-Client-Name", "7"), ("X-YouTube-Client-Version", TV_VERSION), ("Origin", "https://www.youtube.com")],
    )?;
    if status == 401 {
        AUTH.lock().unwrap().access = None;
    }
    if status >= 400 {
        return Err(format!("YouTube ответил {status}: {}", v["error"]["message"].as_str().unwrap_or("без объяснения")));
    }
    Ok(v)
}

// ───────────────────────────── the library ─────────────────────────────

#[derive(Debug, PartialEq, Clone)]
pub struct Playlist {
    pub id: String,
    pub title: String,
    pub count: u64,
    pub cover: Option<String>,
}

/// Every value under `key`, wherever it is in the answer.
fn find_all<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(m) => {
            for (k, c) in m {
                if k == key {
                    out.push(c);
                } else {
                    find_all(c, key, out);
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|c| find_all(c, key, out)),
        _ => {}
    }
}

/// YouTube's text: one string, or pieces to be joined.
fn text(v: &Value) -> String {
    if let Some(s) = v["simpleText"].as_str() {
        return s.to_owned();
    }
    v["runs"].as_array().map(|r| r.iter().filter_map(|x| x["text"].as_str()).collect()).unwrap_or_default()
}

/// "3:45", "1:02:03" → milliseconds.
fn clock(s: &str) -> Option<u64> {
    let mut secs = 0u64;
    for part in s.trim().split(':') {
        secs = secs * 60 + part.parse::<u64>().ok()?;
    }
    (s.contains(':') && secs > 0).then_some(secs * 1000)
}

/// The lines under a tile's title, without the dots between them.
fn tile_lines(tile: &Value) -> Vec<String> {
    let mut items = Vec::new();
    find_all(&tile["metadata"]["tileMetadataRenderer"]["lines"], "lineItemRenderer", &mut items);
    items.iter().map(|i| text(&i["text"]).trim().trim_matches('•').trim().to_owned()).filter(|t| !t.is_empty()).collect()
}

fn tile_cover(tile: &Value) -> Option<String> {
    let url = tile["header"]["tileHeaderRenderer"]["thumbnail"]["thumbnails"].as_array()?.last()?["url"].as_str()?;
    Some(if url.starts_with("//") { format!("https:{url}") } else { url.to_owned() })
}

/// A video tile of the TV app, as a track.
fn tile_track(tile: &Value) -> Option<Track> {
    if !matches!(tile["contentType"].as_str(), None | Some("TILE_CONTENT_TYPE_VIDEO")) {
        return None;
    }
    let id = tile["contentId"].as_str().or_else(|| tile["onSelectCommand"]["watchEndpoint"]["videoId"].as_str()).filter(|v| is_video_id(v))?;
    let title = text(&tile["metadata"]["tileMetadataRenderer"]["title"]);
    let artist = tile_lines(tile).into_iter().next().unwrap_or_default();
    let mut badges = Vec::new();
    find_all(tile, "thumbnailOverlayTimeStatusRenderer", &mut badges);
    let length = badges.first().and_then(|b| clock(&text(&b["text"])));
    Some(Track::youtube(id, &title, artist.strip_suffix(" - Topic").unwrap_or(&artist), length))
}

/// The token of the next page, if the list goes on.
fn next_page(v: &Value) -> Option<String> {
    let mut found = Vec::new();
    find_all(v, "nextContinuationData", &mut found);
    if let Some(t) = found.iter().find_map(|c| c["continuation"].as_str()) {
        return Some(t.to_owned());
    }
    find_all(v, "continuationCommand", &mut found);
    found.iter().find_map(|c| c["token"].as_str()).map(str::to_owned)
}

/// The account's playlists (its own and the saved ones) out of the TV app's page of them.
pub fn read_playlists(v: &Value) -> Vec<Playlist> {
    let mut tiles = Vec::new();
    find_all(v, "tileRenderer", &mut tiles);
    let mut out: Vec<Playlist> = Vec::new();
    for t in tiles {
        let Some(id) = t["contentId"].as_str().filter(|_| t["contentType"].as_str() == Some("TILE_CONTENT_TYPE_PLAYLIST")) else { continue };
        if out.iter().any(|p| p.id == id) || !is_playlist_id(id) {
            continue;
        }
        // «12 видео», «12 videos»: the first number among the lines.
        let count = tile_lines(t).iter().find_map(|l| l.split(|c: char| !c.is_ascii_digit()).find(|n| !n.is_empty())?.parse().ok()).unwrap_or(0);
        out.push(Playlist { id: id.to_owned(), title: text(&t["metadata"]["tileMetadataRenderer"]["title"]), count, cover: tile_cover(t) });
    }
    out
}

/// The tracks on one page the TV app shows, and the token of the next page.
pub fn read_tiles(v: &Value) -> (Vec<Track>, Option<String>) {
    let mut tiles = Vec::new();
    find_all(v, "tileRenderer", &mut tiles);
    (tiles.into_iter().filter_map(tile_track).collect(), next_page(v))
}

/// The tracks on one page of a playlist as the site shows it to anyone, and the next page.
/// Removed and private videos have no length there — they are left out here rather than
/// refused one by one at play time.
pub fn read_public(v: &Value) -> (Vec<Track>, Option<String>) {
    let mut rows = Vec::new();
    find_all(v, "playlistVideoRenderer", &mut rows);
    let tracks = rows
        .into_iter()
        .filter_map(|r| {
            let id = r["videoId"].as_str().filter(|v| is_video_id(v))?;
            let length = number(&r["lengthSeconds"]);
            let artist = text(&r["shortBylineText"]);
            (length > 0).then(|| Track::youtube(id, &text(&r["title"]), artist.strip_suffix(" - Topic").unwrap_or(&artist), Some(length * 1000)))
        })
        .collect();
    (tracks, next_page(v))
}

/// A YouTube search page as playable audio tracks.
pub fn read_search(v: &Value) -> Vec<Track> {
    let mut rows = Vec::new();
    find_all(v, "videoRenderer", &mut rows);
    read_video_rows(rows)
}

fn read_video_rows(rows: Vec<&Value>) -> Vec<Track> {
    let mut ids = std::collections::HashSet::new();
    rows.into_iter()
        .filter_map(|row| {
            let id = row["videoId"].as_str().or_else(|| row["contentId"].as_str()).filter(|id| is_video_id(id))?;
            let title = text(&row["title"]);
            let title = if title.is_empty() {
                row["metadata"]["lockupMetadataViewModel"]["title"]["content"].as_str().unwrap_or("").to_owned()
            } else {
                title
            };
            if title.is_empty() || row["isLiveContent"].as_bool() == Some(true) || !ids.insert(id) {
                return None;
            }
            let artist = row.get("ownerText").or_else(|| row.get("shortBylineText")).map(text).unwrap_or_default();
            let duration = clock(&text(&row["lengthText"]));
            Some(Track::youtube(id, &title, artist.strip_suffix(" - Topic").unwrap_or(&artist), duration))
        })
        .collect()
}

/// Search public YouTube results. The video itself is loaded later through the normal player path.
fn web(agent: &ureq::Agent, method: &str, mut body: Value) -> Result<Value, String> {
    body["context"] = json!({ "client": { "clientName": "WEB", "clientVersion": WEB_VERSION, "hl": "ru", "gl": "US" } });
    let (status, answer) = post(
        agent,
        &format!("https://www.youtube.com/youtubei/v1/{method}?prettyPrint=false"),
        &body,
        &[("X-YouTube-Client-Name", "1"), ("X-YouTube-Client-Version", WEB_VERSION), ("Origin", "https://www.youtube.com")],
    )?;
    if status >= 400 {
        return Err(format!("YouTube ответил {status}"));
    }
    Ok(answer)
}

pub fn search(agent: &ureq::Agent, query: &str) -> Result<Vec<Track>, String> {
    let answer = web(agent, "search", json!({ "query": query }))?;
    let tracks = read_search(&answer);
    if !crate::sc::search_originals() {
        return Ok(tracks);
    }
    let titles = tracks.iter().map(|t| t.title.as_str()).collect::<Vec<_>>();
    let order = crate::sc::originals_first(query, &titles);
    let mut tracks = tracks.into_iter().map(Some).collect::<Vec<_>>();
    Ok(order.into_iter().filter_map(|i| tracks[i].take()).collect())
}

pub fn search_playlists(agent: &ureq::Agent, query: &str) -> Result<Vec<Playlist>, String> {
    let answer = web(agent, "search", json!({ "query": query, "params": "EgIQAw%3D%3D" }))?;
    let mut rows = Vec::new();
    find_all(&answer, "playlistRenderer", &mut rows);
    find_all(&answer, "lockupViewModel", &mut rows);
    Ok(rows.into_iter().filter_map(|row| {
        let id = row["playlistId"].as_str().or_else(|| row["contentId"].as_str().filter(|_| {
            row["contentType"] == "LOCKUP_CONTENT_TYPE_PLAYLIST"
        }))?;
        let title = text(&row["title"]);
        let title = if title.is_empty() {
            row["metadata"]["lockupMetadataViewModel"]["title"]["content"].as_str()?.to_owned()
        } else {
            title
        };
        (is_playlist_id(id) && !title.is_empty()).then(|| Playlist {
            id: id.into(),
            title,
            count: number(&row["videoCount"]),
            cover: None,
        })
    }).collect())
}

pub fn related(agent: &ureq::Agent, video: &str) -> Result<Vec<Track>, String> {
    let answer = web(agent, "next", json!({ "videoId": video }))?;
    let sidebar = &answer["contents"]["twoColumnWatchNextResults"]["secondaryResults"];
    let mut rows = Vec::new();
    for key in ["compactVideoRenderer", "videoRenderer", "lockupViewModel"] {
        find_all(sidebar, key, &mut rows);
    }
    Ok(read_video_rows(rows).into_iter().filter(|t| t.yt.as_deref() != Some(video)).collect())
}

pub fn recommendations(agent: &ureq::Agent) -> Result<Vec<Track>, String> {
    let answer = tv(agent, "browse", json!({ "browseId": "FEwhat_to_watch" }))?;
    Ok(read_tiles(&answer).0)
}

/// The user's own playlists (signed in).
pub fn playlists(agent: &ureq::Agent) -> Result<Vec<Playlist>, String> {
    Ok(read_playlists(&tv(agent, "browse", json!({ "browseId": "FEplaylist_aggregation" }))?))
}

/// A page after a page, at most `most` of them; no track twice.
fn paged(first: Value, most: usize, read: fn(&Value) -> (Vec<Track>, Option<String>), mut more: impl FnMut(&str) -> Result<Value, String>) -> Vec<Track> {
    let mut all: Vec<Track> = Vec::new();
    let mut page = first;
    for n in 0..most {
        let (tracks, next) = read(&page);
        for t in tracks {
            if !all.iter().any(|a| a.id == t.id) {
                all.push(t);
            }
        }
        let Some(token) = next.filter(|_| n + 1 < most) else { break };
        match more(&token) {
            Ok(p) => page = p,
            Err(e) => {
                eprintln!("youtube: the playlist stops at {} tracks: {e}", all.len());
                break;
            }
        }
    }
    all
}

/// A playlist as the signed-in account sees it (its own, private ones and `LIKED` too).
pub fn tracks(agent: &ureq::Agent, playlist: &str) -> Result<Vec<Track>, String> {
    let first = tv(agent, "browse", json!({ "browseId": format!("VL{playlist}") }))?;
    Ok(paged(first, 12, read_tiles, |token| tv(agent, "browse", json!({ "continuation": token }))))
}

/// A playlist anyone can open (public, or by its link), without an account.
pub fn public_tracks(agent: &ureq::Agent, playlist: &str) -> Result<Vec<Track>, String> {
    let web = |body: Value| -> Result<Value, String> {
        web(agent, "browse", body)
    };
    let list = paged(web(json!({ "browseId": format!("VL{playlist}") }))?, 12, read_public, |token| web(json!({ "continuation": token })));
    if list.is_empty() {
        return Err("плейлист пуст или закрыт: закрытые плейлисты играют после входа в YouTube (Настройки → Аккаунт)".into());
    }
    Ok(list)
}

/// Likes a video on the user's account, or takes the like back.
pub fn rate(agent: &ureq::Agent, video: &str, on: bool) -> Result<(), String> {
    tv(agent, if on { "like/like" } else { "like/removelike" }, json!({ "target": { "videoId": video } })).map(|_| ())
}

/// A playlist by its id: the account's view of it when signed in, else the public one.
pub fn playlist(agent: &ureq::Agent, id: &str) -> Result<Vec<Track>, String> {
    if signed_in() {
        match tracks(agent, id) {
            Ok(list) if !list.is_empty() => return Ok(list),
            Ok(_) => {}
            Err(e) => eprintln!("youtube: the account's view of {id}: {e}; the public one"),
        }
    }
    public_tracks(agent, id)
}

/// What a link points at, as tracks. A video inside a playlist starts the playlist from
/// that video; a playlist that cannot be read leaves that video alone.
pub fn load(agent: &ureq::Agent, link: &Link) -> Result<Vec<Track>, String> {
    match link {
        Link::Video(v) => Ok(vec![video(agent, v)?]),
        Link::Playlist(p) => playlist(agent, p),
        Link::VideoIn { video: v, playlist: p } => match playlist(agent, p) {
            Ok(list) if list.iter().any(|t| t.yt.as_deref() == Some(v)) => Ok(from_video(list, v)),
            _ => Ok(vec![video(agent, v)?]),
        },
    }
}

/// The playlist turned so that `video` comes first and what was before it comes last.
pub fn from_video(mut list: Vec<Track>, video: &str) -> Vec<Track> {
    let at = list.iter().position(|t| t.yt.as_deref() == Some(video)).unwrap_or(0);
    list.rotate_left(at);
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_video_is_a_track_of_the_same_queue() {
        let t = Track::youtube("dQw4w9WgXcQ", "Never Gonna Give You Up", "Rick Astley", Some(213_000));
        assert_eq!(t.name(), "Rick Astley — Never Gonna Give You Up");
        assert_eq!(t.cover().as_deref(), Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg"));
        // What the history keeps plays it again.
        assert_eq!(parse_link(t.permalink_url.as_deref().unwrap()), Some(Link::Video("dQw4w9WgXcQ".into())));
        // The number: the same every time, the page's JavaScript keeps it whole, and it
        // is not a SoundCloud id (those are far below).
        assert_eq!(t.id, id_of("dQw4w9WgXcQ"));
        assert!(t.id < 1 << 53 && is_ours(t.id) && !is_ours(2_099_999_999_999));
        assert_ne!(id_of("dQw4w9WgXcQ"), id_of("dQw4w9WgXcR"));
        // No SoundCloud stream is looked for; a jump goes to the segment of that moment.
        assert!(t.candidates().is_empty() && t.stream_seekable());
        assert_eq!(Track::youtube("dQw4w9WgXcQ", "x", "", Some(0)).duration, None);
    }

    #[test]
    fn a_player_answer_names_the_video() {
        let v = json!({ "videoDetails": { "title": "Kerala", "author": "Bonobo - Topic", "lengthSeconds": "237" } });
        let t = read_details(&v, "S0Q4gqBUs7c").unwrap();
        assert_eq!((t.name().as_str(), t.duration), ("Bonobo — Kerala", Some(237_000)));
        assert_eq!(t.yt.as_deref(), Some("S0Q4gqBUs7c"));
        // A refusal has no details.
        assert!(read_details(&json!({ "playabilityStatus": { "status": "LOGIN_REQUIRED" } }), "S0Q4gqBUs7c").is_none());
    }

    #[test]
    fn public_search_rows_become_youtube_tracks() {
        let response = json!({
            "contents": { "twoColumnSearchResultsRenderer": { "primaryContents": {
                "sectionListRenderer": { "contents": [{ "itemSectionRenderer": { "contents": [
                    { "videoRenderer": {
                        "videoId": "S0Q4gqBUs7c",
                        "title": { "runs": [{ "text": "Kerala" }] },
                        "ownerText": { "runs": [{ "text": "Bonobo - Topic" }] },
                        "lengthText": { "simpleText": "3:57" }
                    } },
                    { "videoRenderer": {
                        "videoId": "short",
                        "title": { "simpleText": "Invalid ID" }
                    } }
                ] } }] }
            } } }
        });
        let tracks = read_search(&response);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].name(), "Bonobo — Kerala");
        assert_eq!(tracks[0].duration, Some(237_000));
        assert_eq!(tracks[0].yt.as_deref(), Some("S0Q4gqBUs7c"));
    }

    #[test]
    fn a_link_into_a_playlist_starts_there() {
        let list: Vec<Track> = ["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc"].iter().map(|v| Track::youtube(v, v, "", None)).collect();
        let order = |l: Vec<Track>| l.into_iter().map(|mut t| t.title.remove(0)).collect::<String>();
        assert_eq!(order(from_video(list.clone(), "bbbbbbbbbbb")), "bca");
        assert_eq!(order(from_video(list, "zzzzzzzzzzz")), "abc");
    }

    #[test]
    fn a_refusal_is_not_asked_about_again() {
        // Marked, so that the player skips the track instead of repeating the request.
        assert!(format!("{REFUSED}: {}", explain(&Refusal::Bot)).starts_with(REFUSED));
    }

    #[test]
    fn links_of_every_shape() {
        let v = |s: &str| Some(Link::Video(s.into()));
        assert_eq!(parse_link("https://www.youtube.com/watch?v=jNQXAC9IVRw"), v("jNQXAC9IVRw"));
        assert_eq!(parse_link("https://youtu.be/jNQXAC9IVRw?si=abc"), v("jNQXAC9IVRw"));
        assert_eq!(parse_link("https://music.youtube.com/watch?v=jNQXAC9IVRw&feature=share"), v("jNQXAC9IVRw"));
        assert_eq!(parse_link("m.youtube.com/shorts/jNQXAC9IVRw"), v("jNQXAC9IVRw"));
        assert_eq!(parse_link(" jNQXAC9IVRw "), v("jNQXAC9IVRw"));
        assert_eq!(parse_link("https://music.youtube.com/playlist?list=PLabc_123-x"), Some(Link::Playlist("PLabc_123-x".into())));
        assert_eq!(
            parse_link("https://www.youtube.com/watch?v=jNQXAC9IVRw&list=PLabc&index=3#t=1"),
            Some(Link::VideoIn { video: "jNQXAC9IVRw".into(), playlist: "PLabc".into() })
        );
        // Not YouTube, or nothing to play.
        assert_eq!(parse_link("https://soundcloud.com/watch?v=jNQXAC9IVRw"), None);
        assert_eq!(parse_link("https://www.youtube.com/feed/subscriptions"), None);
        assert_eq!(parse_link("https://www.youtube.com/watch?v=short"), None);
    }

    #[test]
    fn the_request_says_who_we_are() {
        for c in CLIENTS {
            let b = body(c, "dQw4w9WgXcQ", "VISITOR");
            assert_eq!(b["videoId"], "dQw4w9WgXcQ");
            assert_eq!(b["context"]["client"]["clientName"], c.name);
            assert_eq!(b["context"]["client"]["visitorData"], "VISITOR");
            assert!(b["context"]["client"]["osName"].is_string(), "{}: the app's own details", c.name);
        }
        // A new visitor carries no id at all (an empty one is not «none»).
        assert!(body(&CLIENTS[1], "dQw4w9WgXcQ", "")["context"]["client"].get("visitorData").is_none());
    }

    #[test]
    fn the_answer_gives_a_playlist_or_says_why_not() {
        let ok = json!({ "playabilityStatus": { "status": "OK" }, "streamingData": { "hlsManifestUrl": "https://manifest.googlevideo.com/api/manifest/hls_variant/x" } });
        assert_eq!(read_player(&ok).unwrap(), "https://manifest.googlevideo.com/api/manifest/hls_variant/x");
        // The plain file links this answer may also carry are of no use (cut off after a megabyte).
        let files = json!({ "playabilityStatus": { "status": "OK" }, "streamingData": { "adaptiveFormats": [{ "itag": 140, "url": "https://x" }] } });
        assert_eq!(read_player(&files), Err(Refusal::NoSound));
        let refused = |status: &str, reason: &str| read_player(&json!({ "playabilityStatus": { "status": status, "reason": reason } }));
        assert_eq!(refused("LOGIN_REQUIRED", "Sign in to confirm you're not a bot"), Err(Refusal::Bot));
        assert_eq!(refused("LOGIN_REQUIRED", "This video is private"), Err(Refusal::SignIn("This video is private".into())));
        assert_eq!(refused("UNPLAYABLE", "Video unavailable"), Err(Refusal::Unavailable("Video unavailable".into())));
        assert_eq!(read_player(&json!({ "playabilityStatus": { "status": "OK" } })), Err(Refusal::Malformed));
        assert_eq!(read_player(&json!({})), Err(Refusal::Malformed));
    }

    #[test]
    fn the_sound_is_picked_out_of_the_master_playlist() {
        let master = "#EXTM3U\n\
            #EXT-X-MEDIA:URI=\"https://a/low\",TYPE=AUDIO,GROUP-ID=\"233\",NAME=\"Default\",DEFAULT=YES,AUTOSELECT=YES\n\
            #EXT-X-MEDIA:URI=\"https://a/high\",TYPE=AUDIO,GROUP-ID=\"234\",NAME=\"Default\",DEFAULT=YES,AUTOSELECT=YES\n\
            #EXT-X-STREAM-INF:BANDWIDTH=500000,CODECS=\"avc1.4d400c,mp4a.40.5\",RESOLUTION=256x144,AUDIO=\"233\"\nhttps://v/144\n\
            #EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720,AUDIO=\"234\"\nhttps://v/720\n";
        assert_eq!(pick_audio(master), Some(("https://a/high".into(), true)), "the better of the two groups");
        // A dubbed video: the original language, not the dub that happens to be listed last.
        let dubbed = "#EXT-X-MEDIA:URI=\"https://a/en\",TYPE=AUDIO,GROUP-ID=\"234\",NAME=\"English original\",LANGUAGE=\"en\"\n\
            #EXT-X-MEDIA:URI=\"https://a/ru\",TYPE=AUDIO,GROUP-ID=\"234\",NAME=\"Russian dubbed-auto\",LANGUAGE=\"ru\"\n";
        assert_eq!(pick_audio(dubbed), Some(("https://a/en".into(), true)));
        // No renditions: the sound is inside the variants — the lightest of them, to be taken apart.
        let muxed = "#EXT-X-STREAM-INF:BANDWIDTH=2000000\nhttps://v/720\n#EXT-X-STREAM-INF:BANDWIDTH=300000\nhttps://v/144\n";
        assert_eq!(pick_audio(muxed), Some(("https://v/144".into(), false)));
        assert_eq!(pick_audio("#EXTM3U\n"), None);
        // «URI» is not found inside another attribute's name or value.
        assert_eq!(attr("#EXT-X-MEDIA:XURI=\"no\",URI=\"yes\"", "URI"), Some("yes"));
    }

    #[test]
    fn what_follows_a_refusal() {
        assert_eq!(step(&Refusal::Bot, 1), Step::Next);
        assert_eq!(step(&Refusal::Bot, 0), Step::Ask);
        assert_eq!(step(&Refusal::NoSound, 1), Step::Next);
        assert_eq!(step(&Refusal::Unavailable("x".into()), 1), Step::Next);
        assert_eq!(step(&Refusal::Unavailable("x".into()), 0), Step::Skip);
        assert_eq!(step(&Refusal::SignIn("x".into()), 1), Step::Skip);
    }

    #[test]
    fn the_panel_is_told_the_truth() {
        let mut w = Watch::default();
        assert_eq!(w.health, Health::Unknown);
        w.refused(&Refusal::Unavailable("gone".into()));
        assert_eq!(w.health, Health::Unknown, "one removed video says nothing about YouTube");
        w.refused(&Refusal::Malformed);
        w.refused(&Refusal::NoSound);
        assert_eq!(w.health, Health::Unknown);
        w.refused(&Refusal::Malformed);
        assert_eq!(w.health, Health::Broken, "three strange answers in a row");
        w.played();
        assert_eq!(w.health, Health::Works);
        w.refused(&Refusal::Bot);
        assert_eq!(w.health, Health::WantsSignIn);
    }

    /// One transport packet: its id, whether it starts something, its payload (padded).
    fn packet(id: u16, starts: bool, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![0x47, (id >> 8) as u8 | if starts { 0x40 } else { 0 }, id as u8];
        let room = PACKET - 4;
        assert!(payload.len() <= room);
        if payload.len() == room {
            p.push(0x10);
        } else {
            // Stuffing goes in front, in an «adaptation field».
            let fill = room - payload.len() - 1;
            p.push(0x30);
            p.push(fill as u8);
            if fill > 0 {
                p.push(0);
                p.extend(std::iter::repeat_n(0xff, fill - 1));
            }
        }
        p.extend_from_slice(payload);
        assert_eq!(p.len(), PACKET);
        p
    }

    fn transport(sound: &[&[u8]]) -> Vec<u8> {
        // The programme table: programme 1's map is in packets 0x100.
        let pat = [0, 0x00, 0xb0, 13, 0, 1, 0xc1, 0, 0, 0, 1, 0xe1, 0x00, 0, 0, 0, 0];
        // The map: a picture (0x1b) in 0x101, AAC (0x0f) in 0x102.
        let pmt = [0, 0x02, 0xb0, 23, 0, 1, 0xc1, 0, 0, 0xe1, 0x01, 0xf0, 0, 0x1b, 0xe1, 0x01, 0xf0, 0, 0x0f, 0xe1, 0x02, 0xf0, 0, 0, 0, 0, 0];
        let mut ts = packet(0, true, &pat);
        ts.extend(packet(0x100, true, &pmt));
        for (i, frame) in sound.iter().enumerate() {
            ts.extend(packet(0x101, true, &[0, 0, 1, 0xe0, 0, 0, 0x80, 0, 0, 9, 9, 9]));
            // Every other one starts a group: a header of 9 + 5 bytes, then the sound.
            let mut body = if i % 2 == 0 { vec![0, 0, 1, 0xc0, 0, 0, 0x80, 0x80, 5, 1, 2, 3, 4, 5] } else { Vec::new() };
            body.extend_from_slice(frame);
            ts.extend(packet(0x102, i % 2 == 0, &body));
        }
        ts
    }

    #[test]
    fn the_sound_is_taken_out_of_a_transport_stream() {
        let frames: [&[u8]; 3] = [&[0xff, 0xf1, 1, 2, 3], &[4, 5, 6, 7], &[0xff, 0xf1, 8, 9]];
        let ts = transport(&frames);
        assert_eq!(sniff(&ts), None, "seen for what it is");
        let mut out = Vec::new();
        TsAudio::new(&ts[..]).read_to_end(&mut out).unwrap();
        assert_eq!(out, [0xff, 0xf1, 1, 2, 3, 4, 5, 6, 7, 0xff, 0xf1, 8, 9], "the sound alone, in order; no picture, no headers");
        // Cut short or not a transport stream: said, not played as noise.
        assert!(TsAudio::new(&ts[..ts.len() - 10]).read_to_end(&mut Vec::new()).is_err());
        let mut broken = ts.clone();
        broken[PACKET * 2] = 0;
        assert!(TsAudio::new(&broken[..]).read_to_end(&mut Vec::new()).is_err());
        // The other two shapes a segment comes in.
        assert_eq!(sniff(b"ID3\x04\x00\x00\x00\x00\x00\x3f"), Some(Kind::Adts));
        assert_eq!(sniff(&[0xff, 0xf1, 0x50, 0x80]), Some(Kind::Adts));
        assert_eq!(sniff(b"\x00\x00\x00\x1cftypiso5"), Some(Kind::Mp4));
    }

    #[test]
    fn the_second_server_is_the_one_the_link_names() {
        let link = "https://rr1---sn-xguxaxjvh-8v1e.googlevideo.com/videoplayback/id/8cd4/itag/234/mh/x/mm/31%2C29/mn/sn-xguxaxjvh-8v1e%2Csn-ixh7yn7e/ms/au%2Crdu/file/seg.ts";
        assert_eq!(second_server(link).unwrap(), "https://rr1---sn-ixh7yn7e.googlevideo.com/videoplayback/id/8cd4/itag/234/mh/x/mm/31%2C29/mn/sn-xguxaxjvh-8v1e%2Csn-ixh7yn7e/ms/au%2Crdu/file/seg.ts");
        // The other shape of a link: the list is in the query.
        let query = "https://rr4---sn-aaa.googlevideo.com/videoplayback?expire=1&mn=sn-aaa,sn-bbb&ms=au";
        assert_eq!(second_server(query).unwrap(), "https://rr4---sn-bbb.googlevideo.com/videoplayback?expire=1&mn=sn-aaa,sn-bbb&ms=au");
        // Already on the second one, one server only, not such a link: left as it is.
        assert_eq!(or_second("https://rr1---sn-aaa.googlevideo.com/videoplayback/mn/sn-aaa/x"), "https://rr1---sn-aaa.googlevideo.com/videoplayback/mn/sn-aaa/x");
        assert!(second_server("https://example.com/mn/sn-a%2Csn-b/x").is_none());
        // Nothing but a server's name gets into the address.
        assert!(second_server("https://rr1---sn-aaa.googlevideo.com/videoplayback/mn/sn-aaa%2Cevil.example%2Fx/y").is_none());
    }

    #[test]
    fn the_stream_goes_on_after_what_was_read_to_recognise_it() {
        let mut b = Began { head: io::Cursor::new(vec![1, 2, 3]), rest: &[4u8, 5][..] };
        let mut out = Vec::new();
        b.read_to_end(&mut out).unwrap();
        assert_eq!(out, [1, 2, 3, 4, 5]);
    }

    #[test]
    fn signing_in_by_a_code() {
        let c = read_code(&json!({ "device_code": "DEV", "user_code": "ABCD-EFGH", "verification_url": "https://www.google.com/device", "interval": 5, "expires_in": 1800 })).unwrap();
        assert_eq!((c.user.as_str(), c.url.as_str(), c.every, c.lasts), ("ABCD-EFGH", "https://www.google.com/device", 5, 1800));
        // An address that is not a web page is not shown to the user as a link.
        assert_eq!(read_code(&json!({ "device_code": "D", "user_code": "U", "verification_url": "javascript:alert(1)" })).unwrap().url, "https://www.google.com/device");
        assert!(read_code(&json!({ "error": "invalid_client" })).is_none());
        assert_eq!(read_poll(&json!({ "error": "authorization_pending" })), Poll::Waiting);
        assert_eq!(read_poll(&json!({ "error": "slow_down" })), Poll::Slower);
        assert!(matches!(read_poll(&json!({ "error": "expired_token" })), Poll::Failed(_)));
        assert!(matches!(read_poll(&json!({ "error": "access_denied" })), Poll::Failed(_)));
        assert_eq!(read_poll(&json!({ "access_token": "a", "refresh_token": "r", "expires_in": 3600 })), Poll::Done("r".into()));
        assert!(matches!(read_poll(&json!({ "access_token": "a" })), Poll::Failed(_)), "an hour's key alone is not a sign-in");
    }

    fn tile(kind: &str, id: &str, title: &str, lines: &[&str], badge: &str) -> Value {
        let items: Vec<Value> = lines.iter().map(|l| json!({ "lineItemRenderer": { "text": { "simpleText": l } } })).collect();
        json!({ "tileRenderer": {
            "contentType": kind, "contentId": id,
            "metadata": { "tileMetadataRenderer": { "title": { "simpleText": title }, "lines": [{ "lineRenderer": { "items": items } }] } },
            "header": { "tileHeaderRenderer": { "thumbnail": { "thumbnails": [{ "url": "//i.ytimg.com/small.jpg" }, { "url": "//i.ytimg.com/big.jpg" }] },
                "thumbnailOverlays": [{ "thumbnailOverlayTimeStatusRenderer": { "text": { "simpleText": badge } } }] } },
        } })
    }

    #[test]
    fn the_library_is_read() {
        let page = json!({ "contents": [
            tile("TILE_CONTENT_TYPE_PLAYLIST", "PLabcdefghijklmnop", "Работа", &["12 видео"], ""),
            tile("TILE_CONTENT_TYPE_PLAYLIST", "LL", "Понравившиеся", &["•", "340 videos"], ""),
            tile("TILE_CONTENT_TYPE_PLAYLIST", "PLabcdefghijklmnop", "Работа", &["12 видео"], ""),
            tile("TILE_CONTENT_TYPE_VIDEO", "dQw4w9WgXcQ", "not a playlist", &[], "3:33"),
        ] });
        let lists = read_playlists(&page);
        assert_eq!(lists.len(), 2, "each once, and only playlists");
        assert_eq!((lists[0].title.as_str(), lists[0].count, lists[0].cover.as_deref()), ("Работа", 12, Some("https://i.ytimg.com/big.jpg")));
        assert_eq!((lists[1].id.as_str(), lists[1].count), ("LL", 340));

        let page = json!({ "a": [
            tile("TILE_CONTENT_TYPE_VIDEO", "S0Q4gqBUs7c", "Kerala", &["Bonobo - Topic", "•", "1,2 млн просмотров"], "3:57"),
            tile("TILE_CONTENT_TYPE_VIDEO", "dQw4w9WgXcQ", "A mix", &["Someone"], "1:02:03"),
            tile("TILE_CONTENT_TYPE_CHANNEL", "UCxxxxxxxxxxxxxxxxxxxxxx", "A channel", &[], ""),
        ], "b": { "nextContinuationData": { "continuation": "NEXT" } } });
        let (tracks, next) = read_tiles(&page);
        assert_eq!(next.as_deref(), Some("NEXT"));
        assert_eq!(tracks.len(), 2);
        assert_eq!((tracks[0].name().as_str(), tracks[0].duration), ("Bonobo — Kerala", Some(237_000)));
        assert_eq!(tracks[1].duration, Some(3_723_000));
    }

    #[test]
    fn a_playlist_anyone_can_open_is_read_without_an_account() {
        let row = |id: &str, title: &str, by: &str, secs: Option<&str>| json!({ "playlistVideoRenderer": {
            "videoId": id, "title": { "runs": [{ "text": title }] }, "shortBylineText": { "runs": [{ "text": by }] }, "lengthSeconds": secs } });
        let page = json!({ "contents": [
            row("S0Q4gqBUs7c", "Kerala", "Bonobo - Topic", Some("237")),
            row("dQw4w9WgXcQ", "[Private video]", "", None),
            { "continuationItemRenderer": { "continuationEndpoint": { "continuationCommand": { "token": "MORE" } } } },
        ] });
        let (tracks, next) = read_public(&page);
        assert_eq!(next.as_deref(), Some("MORE"));
        assert_eq!(tracks.len(), 1, "a removed or private video is left out");
        assert_eq!((tracks[0].name().as_str(), tracks[0].duration), ("Bonobo — Kerala", Some(237_000)));
    }

    #[test]
    fn a_long_playlist_is_read_page_after_page_and_no_track_twice() {
        let page = |ids: &[&str], next: Option<&str>| {
            let mut tiles: Vec<Value> = ids.iter().map(|id| tile("TILE_CONTENT_TYPE_VIDEO", id, id, &["x"], "1:00")).collect();
            if let Some(n) = next {
                tiles.push(json!({ "nextContinuationData": { "continuation": n } }));
            }
            json!(tiles)
        };
        let mut asked = Vec::new();
        let all = paged(page(&["aaaaaaaaaaa", "bbbbbbbbbbb"], Some("2")), 12, read_tiles, |t| {
            asked.push(t.to_owned());
            match t {
                "2" => Ok(page(&["bbbbbbbbbbb", "ccccccccccc"], Some("3"))),
                _ => Err("the network".into()),
            }
        });
        assert_eq!(asked, ["2", "3"]);
        assert_eq!(all.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), ["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc"], "what was read stays when a page fails");
        // Never more pages than allowed, however long the list says it is.
        let mut n = 0;
        paged(page(&["aaaaaaaaaaa"], Some("x")), 3, read_tiles, |_| {
            n += 1;
            Ok(page(&["aaaaaaaaaaa"], Some("x")))
        });
        assert_eq!(n, 2);
    }
}
