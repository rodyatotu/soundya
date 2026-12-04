//! One library over every service: the account's playlists, likes and «what next» of
//! SoundCloud and YouTube as the player sees them — without asking which is which.

use crate::sc::{self, Client, Track};
use crate::yt;

/// The account's playlists of every service as one list: SoundCloud's, then YouTube's.
/// One of the two failing does not hide the other.
pub fn library_all(client: &Client, covers: bool) -> sc::Res<Vec<sc::PlaylistInfo>> {
    let mine = if client.has_token() || !yt::signed_in() {
        if covers { client.library_with_covers() } else { client.library() }
    } else {
        Ok(Vec::new())
    };
    let theirs = youtube_lists(client);
    match mine {
        Ok(mut lists) => {
            lists.extend(theirs);
            Ok(lists)
        }
        Err(e) if theirs.is_empty() => Err(e),
        Err(e) => {
            eprintln!("library: soundcloud: {e}");
            Ok(theirs)
        }
    }
}

/// The user's YouTube playlists in the library's shape; none while YouTube is not connected.
pub fn youtube_lists(client: &Client) -> Vec<sc::PlaylistInfo> {
    if !yt::signed_in() {
        return Vec::new();
    }
    match yt::playlists(&yt::via(&client.agent())) {
        Ok(lists) => lists.into_iter().map(youtube_list).collect(),
        Err(e) => {
            eprintln!("library: youtube: {e}");
            Vec::new()
        }
    }
}

pub fn youtube_list(p: yt::Playlist) -> sc::PlaylistInfo {
    sc::PlaylistInfo {
        link: yt::playlist_link(&p.id),
        id: yt::playlist_key(&p.id),
        title: p.title,
        user: "YouTube".into(),
        count: p.count,
        art: p.cover.unwrap_or_default(),
        source: "yt",
    }
}

/// A playlist of the library by its id, whichever service it is from.
pub fn open_playlist(client: &Client, id: &str, link: &str) -> sc::Res<Vec<Track>> {
    match id.strip_prefix("yt:") {
        Some(list) => Ok(yt::playlist(&yt::via(&client.agent()), list)?),
        None => client.open_playlist(id, link),
    }
}

/// «Мои лайки»: SoundCloud's, then YouTube's.
pub fn all_likes(client: &Client) -> sc::Res<Vec<Track>> {
    if !yt::signed_in() {
        return client.likes();
    }
    let theirs = yt::tracks(&yt::via(&client.agent()), yt::LIKED).unwrap_or_else(|e| {
        eprintln!("likes: youtube: {e}");
        Vec::new()
    });
    match client.likes() {
        Ok(mut likes) => {
            likes.extend(theirs);
            Ok(likes)
        }
        Err(e) if theirs.is_empty() => Err(e),
        Err(_) => Ok(theirs),
    }
}

pub fn like_on(client: &Client, id: u64, video: Option<&str>, on: bool) -> sc::Res<()> {
    match video {
        Some(_) if !yt::signed_in() => Err("лайки YouTube работают после входа в YouTube (Настройки → Аккаунт)".into()),
        Some(v) => Ok(yt::rate(&yt::via(&client.agent()), v, on)?),
        None => client.set_like(id, on),
    }
}

/// What to go on with after `track`. YouTube has no «related» to ask for, so for a video
/// it is what SoundCloud plays after the same song.
pub fn related_to(client: &Client, track: &Track) -> sc::Res<Vec<Track>> {
    if track.yt.is_none() {
        return client.related(track.id);
    }
    match client.search_tracks(&track.name())?.first() {
        Some(same) => client.related(same.id),
        None => Ok(Vec::new()),
    }
}

/// A playlist's title has every word of what was typed.
pub fn named_like(title: &str, typed: &str) -> bool {
    let title = title.to_lowercase();
    let typed = typed.to_lowercase();
    typed.split_whitespace().next().is_some() && typed.split_whitespace().all(|w| title.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_youtube_playlist_sits_in_the_same_library() {
        let p = youtube_list(yt::Playlist { id: "PLabc".into(), title: "Работа".into(), count: 42, cover: None });
        assert_eq!((p.id.as_str(), p.source, p.count), ("yt:PLabc", "yt", 42));
        assert_eq!(p.link, "https://www.youtube.com/playlist?list=PLabc");
    }

    #[test]
    fn the_search_line_finds_playlists_by_their_words() {
        assert!(named_like("Lo-Fi для работы", "работы lo-fi"));
        assert!(!named_like("Lo-Fi для работы", "работы джаз"));
        assert!(!named_like("Lo-Fi", "  "));
    }

    #[test]
    fn a_like_goes_to_the_service_the_track_is_from() {
        // (The only test that touches the switch: it is one for the whole program.)
        yt::set_on(true, "");
        assert!(yt::on() && !yt::signed_in());
        yt::set_on(false, "a-saved-sign-in");
        assert!(!yt::on() && !yt::signed_in(), "switched off is off, sign-in or not");
        yt::set_on(true, "a-saved-sign-in");
        assert!(yt::signed_in());
        yt::set_on(true, "");
        // YouTube goes through zapret when it is switched on and the settings say so
        // (no proxy of its own: `Settings::youtube_through_zapret`).
        yt::configure((true, "", "socks5://10.0.0.2:1080", false));
        assert!(yt::on() && !yt::through_zapret());
        yt::configure((false, "", "", true));
        assert!(!yt::through_zapret(), "YouTube is off: nothing of it is touched");
        yt::configure((true, "", "", true));
        assert!(yt::through_zapret());
        yt::configure((true, "", "", false));
        // Not connected: said so, and nothing is sent anywhere.
        let client = Client::new(None, "");
        let e = like_on(&client, yt::id_of("dQw4w9WgXcQ"), Some("dQw4w9WgXcQ"), true).unwrap_err().to_string();
        assert!(e.contains("YouTube"), "{e}");
    }
}
