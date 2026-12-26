//! Sanitisation of untrusted metadata before it reaches the terminal.

use crate::protocol::DaemonSnapshot;
use deezer_core::api::models::{
    AlbumData, AlbumDetail, DisplayItem, PlaylistData, PlaylistDetail, TrackData,
};

/// Maximum number of characters kept from a single metadata field for window titles / status.
const MAX_FIELD_LEN: usize = 100;

/// Returns `true` for control characters (C0, DEL, C1) and Unicode BiDi /
/// zero-width format characters that can spoof text or inject terminal escapes.
#[inline]
fn is_unsafe_terminal_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

/// Strip control and BiDi characters from a string coming from the Deezer API
/// and cap its length (used for window titles and `--status` output).
pub fn sanitize(s: &str) -> String {
    s.chars()
        .filter(|&c| !is_unsafe_terminal_char(c))
        .take(MAX_FIELD_LEN)
        .collect()
}

/// Strip unsafe control/BiDi characters in-place with a zero-allocation fast
/// path for clean strings.
pub fn sanitize_in_place(s: &mut String) {
    if s.chars().any(is_unsafe_terminal_char) {
        s.retain(|c| !is_unsafe_terminal_char(c));
    }
}

fn sanitize_track(t: &mut TrackData) {
    sanitize_in_place(&mut t.title);
    sanitize_in_place(&mut t.artist);
    sanitize_in_place(&mut t.album);
}

fn sanitize_display_item(item: &mut DisplayItem) {
    sanitize_in_place(&mut item.col1);
    sanitize_in_place(&mut item.col2);
    sanitize_in_place(&mut item.col3);
    sanitize_in_place(&mut item.col4);
}

fn sanitize_album_data(a: &mut AlbumData) {
    sanitize_in_place(&mut a.title);
    sanitize_in_place(&mut a.artist);
}

fn sanitize_playlist_data(p: &mut PlaylistData) {
    sanitize_in_place(&mut p.title);
    sanitize_in_place(&mut p.author);
}

fn sanitize_album_detail(detail: &mut AlbumDetail) {
    sanitize_in_place(&mut detail.title);
    sanitize_in_place(&mut detail.artist);
    sanitize_in_place(&mut detail.release_date);
    sanitize_in_place(&mut detail.label);
    for t in &mut detail.tracks {
        sanitize_track(t);
    }
}

fn sanitize_playlist_detail(detail: &mut PlaylistDetail) {
    sanitize_in_place(&mut detail.title);
    sanitize_in_place(&mut detail.creator);
    for t in &mut detail.tracks {
        sanitize_track(t);
    }
}

/// Sanitize all attacker-influenced metadata fields in a `DaemonSnapshot`
/// before they reach the TUI renderer, preventing ANSI/OSC/BiDi injection.
pub fn sanitize_snapshot(snap: &mut DaemonSnapshot) {
    if let Some(ref mut t) = snap.current_track {
        sanitize_track(t);
    }
    for t in &mut snap.queue {
        sanitize_track(t);
    }
    for t in &mut snap.search_results {
        sanitize_track(t);
    }
    for item in &mut snap.search_display {
        sanitize_display_item(item);
    }
    for t in &mut snap.favorites {
        sanitize_track(t);
    }
    for item in &mut snap.favorites_display {
        sanitize_display_item(item);
    }
    for t in &mut snap.offline_tracks {
        sanitize_track(&mut t.track);
    }
    for a in &mut snap.offline_albums {
        sanitize_album_detail(a);
    }
    for p in &mut snap.offline_playlists {
        sanitize_playlist_detail(p);
    }
    for a in &mut snap.new_releases {
        sanitize_album_data(a);
    }
    for r in &mut snap.radios {
        sanitize_in_place(&mut r.title);
    }
    for m in &mut snap.moods {
        sanitize_in_place(&mut m.title);
    }
    for g in &mut snap.genres {
        sanitize_in_place(&mut g.name);
    }
    for p in &mut snap.playlists {
        sanitize_playlist_data(p);
    }
    if let Some(ref mut detail) = snap.album_detail {
        sanitize_album_detail(detail);
    }
    if let Some(ref mut detail) = snap.artist_detail {
        sanitize_in_place(&mut detail.name);
        for t in &mut detail.top_tracks {
            sanitize_track(t);
        }
        for a in &mut detail.albums {
            sanitize_in_place(&mut a.title);
            sanitize_in_place(&mut a.release_date);
        }
        for s in &mut detail.similar_artists {
            sanitize_in_place(&mut s.name);
        }
    }
    if let Some(ref mut detail) = snap.playlist_detail {
        sanitize_playlist_detail(detail);
    }
    if let Some(ref mut detail) = snap.genre_detail {
        sanitize_in_place(&mut detail.name);
        for p in &mut detail.playlists {
            sanitize_playlist_data(p);
        }
        for a in &mut detail.new_releases {
            sanitize_album_data(a);
        }
        for a in &mut detail.artists {
            sanitize_in_place(&mut a.name);
        }
    }
    for p in &mut snap.family_profiles {
        sanitize_in_place(&mut p.name);
    }
    if let Some(ref mut name) = snap.user_name {
        sanitize_in_place(name);
    }
    if let Some(ref mut msg) = snap.status_msg {
        sanitize_in_place(msg);
    }
    if let Some(ref mut err) = snap.login_error {
        sanitize_in_place(err);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_bel_escape_and_bidi() {
        assert_eq!(
            sanitize("Song\x07\x1b]52;c;cGF5bG9hZA==\x07"),
            "Song]52;c;cGF5bG9hZA=="
        );
        assert_eq!(sanitize("Song\x1b[2J"), "Song[2J");
        assert_eq!(sanitize("Track\u{202E}gp3.exe"), "Trackgp3.exe");
    }

    #[test]
    fn strips_newlines_and_c1() {
        assert_eq!(sanitize("Line\nBreak\r\t"), "LineBreak");
        assert_eq!(sanitize("A\u{0090}B"), "AB");
    }

    #[test]
    fn keeps_normal_text_and_truncates() {
        assert_eq!(sanitize("Björk — Jóga (Live)"), "Björk — Jóga (Live)");
        assert_eq!(sanitize(&"a".repeat(250)).chars().count(), MAX_FIELD_LEN);
    }
}
