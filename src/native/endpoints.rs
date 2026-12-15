//! Static endpoints observed in the reference ELF (`strings spotify`).
//! Observation is not proof of the current runtime contract; each entry
//! keeps its recovery status. See `docs/reference.md` for provenance.

/// Access-point resolution (`apresolve`): maps a session to a concrete AP host.
pub const AP_RESOLVE: &str = "https://apresolve.spotify.com/v2";

/// Native credential login (v4; v3 also present in the binary).
pub const LOGIN5_V4: &str = "https://login5.spotify.com/v4/login";
pub const LOGIN5_V3: &str = "https://login5.spotify.com/v3/login";

/// One-time-token login path, observed alongside `oauth2/device/authorize`.
pub const LOGIN_OTT: &str = "https://accounts.spotify.com/login/ott/v2";
pub const DEVICE_AUTHORIZE: &str = "https://accounts.spotify.com/oauth2/device/authorize";

/// Client-token service: issues tokens after challenge answers
/// (hashcash / HMAC / JS evaluation challenges were named in the binary).
pub const CLIENT_TOKEN: &str = "https://clienttoken.spotify.com/v1/clienttoken";

/// Dealer (Mercury/Connect) websocket root. Path/framing not yet observed.
pub const DEALER_WSS: &str = "wss://dealer.g2.spotify.com";

pub const SPCLIENT_BASE: &str = "https://spclient.wg.spotify.com";

/// Playlist metadata v2 (`{uri}` is the `spotify:playlist:…` URI).
pub const SPCLIENT_PLAYLIST_V2: &str = "https://spclient.wg.spotify.com/playlist/v2/playlist/";

pub const SPCLIENT_IDENTITY_USER: &str =
    "https://spclient.wg.spotify.com/identity/v3/user/username/";
pub const SPCLIENT_REMOTE_CONFIG: &str =
    "https://spclient.wg.spotify.com/remote-config-resolver/v3/configuration";
pub const SPCLIENT_NEBULA_ATTRIBUTES: &str =
    "https://spclient.wg.spotify.com/nebula/v1/configuration/attributes";

/// HLS audio delivery (`sneaktables`): master and media playlists.
pub const SPCLIENT_HLS_MASTER_TEMPLATE: &str =
    "https://spclient.wg.spotify.com/sneaktables/v2/hls/4/{source_id}/master.m3u8";
pub const SPCLIENT_HLS_AUDIO_TEMPLATE: &str =
    "https://spclient.wg.spotify.com/sneaktables/v2/hls/4/{file_id}/audio.m3u8";

/// Cover-art CDN prefix observed in the binary.
pub const IMAGE_CDN_PREFIX: &str = "https://i.scdn.co/image/";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observed_endpoints_are_https_or_wss() {
        for endpoint in [
            AP_RESOLVE,
            LOGIN5_V4,
            LOGIN5_V3,
            LOGIN_OTT,
            DEVICE_AUTHORIZE,
            CLIENT_TOKEN,
            DEALER_WSS,
            SPCLIENT_PLAYLIST_V2,
            SPCLIENT_HLS_MASTER_TEMPLATE,
        ] {
            assert!(
                endpoint.starts_with("https://") || endpoint.starts_with("wss://"),
                "{endpoint}"
            );
        }
        assert!(SPCLIENT_HLS_MASTER_TEMPLATE.contains("{source_id}"));
        assert!(SPCLIENT_HLS_AUDIO_TEMPLATE.contains("{file_id}"));
    }
}
