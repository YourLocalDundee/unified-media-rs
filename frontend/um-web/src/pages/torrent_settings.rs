//! The download client's settings: nine tabs of its own preferences (read from
//! `/api/qbit/app/preferences`, a tab's changes saved together through `setPreferences`) and the
//! Interface tab, which is this app's own list preferences in the browser.
//!
//! The reference wrote each tab out by hand; here every row is a line of data in `TABS` and one
//! renderer draws them, with the same labels, controls, ranges and show-when rules. A tab's dirty
//! mark and its save cover exactly the fields its rows show (the reference's hand-kept field lists
//! filed the proxy switches under Connection although the Privacy tab shows them).

use leptos::prelude::*;
use serde_json::{json, Map, Value};

use crate::api;

#[derive(Clone, Copy)]
enum Kind {
    Toggle,
    Num(Option<i64>, Option<i64>),
    Ratio,
    Text(&'static str, &'static str),
    Password,
    Select(&'static [(i64, &'static str)]),
    SelectText(&'static [(&'static str, &'static str)]),
    Area(u32, &'static str, &'static str),
    Time(&'static str),
    Port,
    ProxyPassword,
}

#[derive(Clone, Copy)]
struct Row {
    key: &'static str,
    label: &'static str,
    desc: &'static str,
    kind: Kind,
    /// Every key here must be on (true, or a non-zero number) for the row to show.
    when: &'static [&'static str],
}

const fn r(key: &'static str, label: &'static str, kind: Kind) -> Row {
    Row {
        key,
        label,
        desc: "",
        kind,
        when: &[],
    }
}
const fn w(
    when: &'static [&'static str],
    key: &'static str,
    label: &'static str,
    kind: Kind,
) -> Row {
    Row {
        key,
        label,
        desc: "",
        kind,
        when,
    }
}
const T: Kind = Kind::Toggle;
const N: Kind = Kind::Num(None, None);
const N0: Kind = Kind::Num(Some(0), None);
const N1: Kind = Kind::Num(Some(1), None);
const PORT: Kind = Kind::Num(Some(1), Some(65535));
const TX: Kind = Kind::Text("", "w-64");
const fn tx(ph: &'static str) -> Kind {
    Kind::Text(ph, "w-64")
}

type Section = (&'static str, &'static [Row]);

const OS_CACHE: &[(i64, &str)] = &[
    (0, "Disable OS Cache"),
    (1, "Enable OS Cache"),
    (2, "Write Through"),
];

const DOWNLOADS: &[Section] = &[
    (
        "Save Locations",
        &[
            r("save_path", "Default Save Path", TX),
            r(
                "temp_path_enabled",
                "Keep incomplete files in separate folder",
                T,
            ),
            w(
                &["temp_path_enabled"],
                "temp_path",
                "Incomplete Files Location",
                TX,
            ),
            r(
                "export_dir",
                "Export .torrent files to",
                tx("Leave empty to disable"),
            ),
            r(
                "export_dir_fin",
                "Export .torrent files for finished downloads to",
                tx("Leave empty to disable"),
            ),
        ],
    ),
    (
        "Download Behavior",
        &[
            r(
                "incomplete_files_ext",
                "Append .!qB extension to incomplete files",
                T,
            ),
            r(
                "preallocate_all",
                "Pre-allocate disk space for all files",
                T,
            ),
            r(
                "create_subfolder_enabled",
                "Create subfolder for multi-file torrents",
                T,
            ),
            r("start_paused_enabled", "Start torrents in paused state", T),
            r(
                "auto_tmm_enabled",
                "Automatic Torrent Management by default",
                T,
            ),
            r(
                "auto_delete_mode",
                "Delete .torrent files after adding",
                Kind::Select(&[
                    (0, "Never"),
                    (1, "Always"),
                    (2, "Only when download finished"),
                ]),
            ),
        ],
    ),
    (
        "Automatic Torrent Management",
        &[
            r(
                "torrent_changed_tmm_enabled",
                "Relocate torrent when its Category's save path changes",
                T,
            ),
            r(
                "save_path_changed_tmm_enabled",
                "Relocate torrent when the default save path changes",
                T,
            ),
            r(
                "category_changed_tmm_enabled",
                "Relocate torrent when its Category changes",
                T,
            ),
            r(
                "use_category_paths_in_manual_mode",
                "Use Category paths in manual mode",
                T,
            ),
        ],
    ),
    (
        "Content Layout",
        &[
            r(
                "torrent_content_layout",
                "Torrent content layout",
                Kind::SelectText(&[
                    ("Original", "Original"),
                    ("Subfolder", "Subfolder"),
                    ("NoSubfolder", "No Subfolder"),
                ]),
            ),
            r(
                "torrent_stop_condition",
                "Torrent stop condition",
                Kind::SelectText(&[
                    ("None", "None"),
                    ("MetadataReceived", "Metadata received"),
                    ("FilesChecked", "Files checked"),
                ]),
            ),
            r("add_to_top_of_queue", "Add torrents to top of queue", T),
            r("add_stopped_enabled", "Add torrents in stopped state", T),
            r(
                "merge_trackers",
                "Merge trackers when adding duplicate torrent",
                T,
            ),
        ],
    ),
    (
        "File Exclusions",
        &[
            r(
                "excluded_file_names_enabled",
                "Enable file name exclusion patterns",
                T,
            ),
            w(
                &["excluded_file_names_enabled"],
                "excluded_file_names",
                "Exclusion patterns (one per line)",
                Kind::Area(3, "*.nfo\n*.txt", ""),
            ),
        ],
    ),
    (
        "Run External Program",
        &[
            r(
                "autorun_on_torrent_added_enabled",
                "Run program when torrent is added",
                T,
            ),
            w(
                &["autorun_on_torrent_added_enabled"],
                "autorun_on_torrent_added_program",
                "Program path/arguments (%f=path, %n=name)",
                Kind::Text("/usr/bin/notify-send %n", "w-96"),
            ),
            r("autorun_enabled", "Run program when download finishes", T),
            w(
                &["autorun_enabled"],
                "autorun_program",
                "Program path/arguments (%f=path, %n=name)",
                Kind::Text("/usr/bin/notify-send %n", "w-96"),
            ),
        ],
    ),
    (
        "Email Notifications",
        &[
            r("mail_notification_enabled", "Enable email notifications", T),
            w(
                &["mail_notification_enabled"],
                "mail_notification_smtp",
                "SMTP server",
                tx("smtp.example.com"),
            ),
            w(
                &["mail_notification_enabled"],
                "mail_notification_ssl_enabled",
                "Use SSL",
                T,
            ),
            w(
                &["mail_notification_enabled"],
                "mail_notification_sender",
                "From address",
                tx("qbt@example.com"),
            ),
            w(
                &["mail_notification_enabled"],
                "mail_notification_email",
                "To address",
                tx("you@example.com"),
            ),
            w(
                &["mail_notification_enabled"],
                "mail_notification_auth_enabled",
                "Use authentication",
                T,
            ),
            w(
                &[
                    "mail_notification_enabled",
                    "mail_notification_auth_enabled",
                ],
                "mail_notification_username",
                "SMTP username",
                TX,
            ),
            w(
                &[
                    "mail_notification_enabled",
                    "mail_notification_auth_enabled",
                ],
                "mail_notification_password",
                "SMTP password",
                Kind::Password,
            ),
        ],
    ),
];

const I2P: &[&str] = &["i2p_enabled"];
const CONNECTION: &[Section] = &[
    (
        "Listening Port",
        &[
            r("listen_port", "Listening Port", Kind::Port),
            r("upnp", "Enable UPnP / NAT-PMP port forwarding", T),
            r("random_port", "Use random port on each startup", T),
            r(
                "upnp_lease_duration",
                "UPnP lease duration (seconds, 0=permanent)",
                N0,
            ),
        ],
    ),
    (
        "Connections",
        &[
            r(
                "encryption",
                "Encryption Mode",
                Kind::Select(&[
                    (0, "Prefer encryption"),
                    (1, "Force encryption on"),
                    (2, "Disable encryption"),
                ]),
            ),
            r(
                "dht",
                "Enable DHT (decentralized network to find peers without a tracker)",
                T,
            ),
            r("pex", "Enable Peer Exchange (PeX)", T),
            r("lsd", "Enable Local Service Discovery (LSD)", T),
        ],
    ),
    (
        "Connection Limits",
        &[
            r(
                "max_connec",
                "Global maximum connections (-1 = unlimited)",
                N,
            ),
            r(
                "max_connec_per_torrent",
                "Maximum connections per torrent",
                N,
            ),
            r("max_uploads", "Maximum upload slots (-1 = unlimited)", N),
            r(
                "max_uploads_per_torrent",
                "Maximum upload slots per torrent",
                N,
            ),
        ],
    ),
    (
        "Outgoing Ports",
        &[
            r(
                "outgoing_ports_min",
                "Outgoing port range minimum (0 = disabled)",
                Kind::Num(Some(0), Some(65535)),
            ),
            r(
                "outgoing_ports_max",
                "Outgoing port range maximum",
                Kind::Num(Some(0), Some(65535)),
            ),
        ],
    ),
    (
        "Protocol",
        &[
            r(
                "bittorrent_protocol",
                "Preferred BitTorrent protocol",
                Kind::Select(&[(0, "TCP and uTP"), (1, "TCP"), (2, "uTP")]),
            ),
            r("connection_speed", "Outgoing connections per second", N0),
        ],
    ),
    (
        "Network Interface",
        &[
            r(
                "current_network_interface",
                "Network interface",
                tx("(any)"),
            ),
            r(
                "current_interface_address",
                "Optional IP address",
                tx("(any IP)"),
            ),
        ],
    ),
    (
        "I2P",
        &[
            r("i2p_enabled", "Enable I2P torrents", T),
            w(I2P, "i2p_address", "I2P SAM host", tx("127.0.0.1")),
            w(I2P, "i2p_port", "I2P SAM port", PORT),
            w(I2P, "i2p_mixed_mode", "Mixed mode (I2P + clearnet)", T),
            w(
                I2P,
                "i2p_inbound_quantity",
                "Inbound tunnels",
                Kind::Num(Some(1), Some(16)),
            ),
            w(
                I2P,
                "i2p_outbound_quantity",
                "Outbound tunnels",
                Kind::Num(Some(1), Some(16)),
            ),
            w(
                I2P,
                "i2p_inbound_length",
                "Inbound tunnel hops",
                Kind::Num(Some(0), Some(7)),
            ),
            w(
                I2P,
                "i2p_outbound_length",
                "Outbound tunnel hops",
                Kind::Num(Some(0), Some(7)),
            ),
        ],
    ),
];

const SCHED: &[&str] = &["scheduler_enabled"];
const SPEED: &[Section] = &[
    (
        "Global Rate Limits",
        &[
            r(
                "dl_limit",
                "Global Download Rate Limit (KB/s, 0 = unlimited)",
                N0,
            ),
            r(
                "up_limit",
                "Global Upload Rate Limit (KB/s, 0 = unlimited)",
                N0,
            ),
        ],
    ),
    (
        "Alternative Rate Limits",
        &[
            r("alt_dl_limit", "Alternative Download Rate Limit (KB/s)", N0),
            r("alt_up_limit", "Alternative Upload Rate Limit (KB/s)", N0),
            r("scheduler_enabled", "Schedule alternative speed limits", T),
            w(
                SCHED,
                "schedule_from_hour",
                "From",
                Kind::Time("schedule_from_min"),
            ),
            w(
                SCHED,
                "schedule_to_hour",
                "To",
                Kind::Time("schedule_to_min"),
            ),
            w(
                SCHED,
                "scheduler_days",
                "On days",
                Kind::Select(&[
                    (0, "Every day"),
                    (1, "Weekdays"),
                    (2, "Weekends"),
                    (3, "Monday"),
                    (4, "Tuesday"),
                    (5, "Wednesday"),
                    (6, "Thursday"),
                    (7, "Friday"),
                    (8, "Saturday"),
                    (9, "Sunday"),
                ]),
            ),
        ],
    ),
    (
        "Protocol Overhead",
        &[
            r("limit_utp_rate", "Limit uTP protocol speed separately", T),
            r(
                "limit_tcp_overhead",
                "Limit overhead for protocol communications",
                T,
            ),
            r(
                "limit_lan_peers",
                "Apply speed limits to peers on local network",
                T,
            ),
        ],
    ),
];

const BITTORRENT: &[Section] = &[
    (
        "Privacy",
        &[Row {
            key: "anonymous_mode",
            label: "Anonymous Mode",
            desc: "Hides client identity from trackers and peers",
            kind: T,
            when: &[],
        }],
    ),
    (
        "Seeding Limits",
        &[
            r("max_ratio_enabled", "Enable seeding ratio limit", T),
            w(
                &["max_ratio_enabled"],
                "max_ratio",
                "Stop seeding when ratio reaches",
                Kind::Ratio,
            ),
            r("max_seeding_time_enabled", "Enable seeding time limit", T),
            w(
                &["max_seeding_time_enabled"],
                "max_seeding_time",
                "Stop seeding after (minutes)",
                N0,
            ),
            r(
                "max_inactive_seeding_time_enabled",
                "Enable inactivity limit for seeding",
                T,
            ),
            w(
                &["max_inactive_seeding_time_enabled"],
                "max_inactive_seeding_time",
                "Stop seeding if inactive for (minutes)",
                N0,
            ),
            r(
                "max_ratio_act",
                "Action when limit reached",
                Kind::Select(&[(0, "Pause"), (1, "Remove"), (3, "Remove with files")]),
            ),
        ],
    ),
    (
        "Announce",
        &[
            r(
                "announce_to_all_trackers",
                "Announce to all trackers in a tier simultaneously",
                T,
            ),
            r(
                "announce_to_all_tiers",
                "Announce to all tiers simultaneously",
                T,
            ),
            r(
                "announce_ip",
                "IP address announced to trackers",
                tx("Leave empty to use default"),
            ),
        ],
    ),
    (
        "Tracker Augmentation",
        &[
            r(
                "add_trackers_enabled",
                "Automatically add trackers to new torrents",
                T,
            ),
            w(
                &["add_trackers_enabled"],
                "add_trackers",
                "Trackers to add (one per line)",
                Kind::Area(4, "https://tracker.example.com/announce", ""),
            ),
            r(
                "add_trackers_from_url_enabled",
                "Fetch additional trackers from URL",
                T,
            ),
            w(
                &["add_trackers_from_url_enabled"],
                "add_trackers_url",
                "Tracker list URL",
                Kind::Text("https://example.com/trackers.txt", "w-80"),
            ),
            r(
                "max_active_checking_torrents",
                "Max active checking torrents",
                N1,
            ),
        ],
    ),
];

const QUEUE: &[Section] = &[
    (
        "Queue Settings",
        &[
            r("queueing_enabled", "Enable torrent queuing", T),
            r(
                "max_active_downloads",
                "Maximum active downloads",
                Kind::Num(Some(-1), None),
            ),
            r(
                "max_active_uploads",
                "Maximum active uploads",
                Kind::Num(Some(-1), None),
            ),
            r(
                "max_active_torrents",
                "Maximum active torrents",
                Kind::Num(Some(-1), None),
            ),
        ],
    ),
    (
        "Slow Torrent Detection",
        &[
            r(
                "dont_count_slow_torrents",
                "Do not count slow torrents in active limits",
                T,
            ),
            r(
                "slow_torrent_dl_rate_threshold",
                "Slow torrent download rate threshold (KB/s)",
                N0,
            ),
            r(
                "slow_torrent_ul_rate_threshold",
                "Slow torrent upload rate threshold (KB/s)",
                N0,
            ),
            r(
                "slow_torrent_inactive_timer",
                "Inactive timeout (seconds)",
                N0,
            ),
        ],
    ),
];

const PROXY: &[&str] = &["proxy_type"];
const PRIVACY: &[Section] = &[
    (
        "Proxy",
        &[
            r(
                "proxy_type",
                "Proxy Type",
                Kind::Select(&[(0, "None"), (1, "HTTP"), (2, "SOCKS4"), (3, "SOCKS5")]),
            ),
            w(PROXY, "proxy_ip", "Proxy host", tx("hostname or IP")),
            w(PROXY, "proxy_port", "Proxy port", PORT),
            w(PROXY, "proxy_auth_enabled", "Use authentication", T),
            w(
                &["proxy_type", "proxy_auth_enabled"],
                "proxy_username",
                "Username",
                TX,
            ),
            w(
                &["proxy_type", "proxy_auth_enabled"],
                "proxy_password",
                "Password",
                Kind::ProxyPassword,
            ),
            w(
                PROXY,
                "proxy_peer_connections",
                "Use proxy for peer connections",
                T,
            ),
            w(
                PROXY,
                "proxy_torrents_only",
                "Use proxy for torrents only",
                T,
            ),
            w(PROXY, "proxy_bittorrent", "Use proxy for BitTorrent", T),
            w(PROXY, "proxy_rss", "Use proxy for RSS", T),
            w(PROXY, "proxy_misc", "Use proxy for general purposes", T),
            w(
                PROXY,
                "proxy_hostname_lookup",
                "Perform hostname lookup via proxy",
                T,
            ),
        ],
    ),
    (
        "IP Filter",
        &[
            r("ip_filter_enabled", "Enable IP filter", T),
            w(
                &["ip_filter_enabled"],
                "ip_filter_path",
                "IP filter file path",
                tx("/path/to/filter.dat"),
            ),
            w(
                &["ip_filter_enabled"],
                "ip_filter_trackers",
                "Apply IP filter to trackers",
                T,
            ),
        ],
    ),
    (
        "Banned IP Addresses",
        &[r(
            "banned_IPs",
            "Banned IP addresses (one per line)",
            Kind::Area(6, "192.168.1.100\n10.0.0.0/8", ""),
        )],
    ),
];

const ADVANCED: &[Section] = &[
    (
        "Disk I/O",
        &[
            r("async_io_threads", "Asynchronous I/O threads", N1),
            r("hashing_threads", "Hashing threads", N1),
            r("file_pool_size", "File pool size", N1),
            r(
                "checking_memory_use",
                "Outstanding memory when checking (MiB)",
                N0,
            ),
            r(
                "disk_cache",
                "Disk cache (MiB, -1=auto)",
                Kind::Num(Some(-1), None),
            ),
            r("disk_cache_ttl", "Disk cache expiry (seconds)", N0),
            r("disk_queue_size", "Disk queue size", N0),
            r("use_os_cache", "Use OS cache", T),
            r("enable_coalesce_read_write", "Coalesce reads & writes", T),
            r("enable_piece_extent_affinity", "Piece extent affinity", T),
            r(
                "enable_upload_suggestions",
                "Send upload piece suggestions",
                T,
            ),
            r(
                "disk_io_type",
                "Disk I/O type",
                Kind::Select(&[
                    (0, "Default"),
                    (1, "Memory Mapped Files"),
                    (2, "POSIX"),
                    (3, "Simple Read/Write"),
                ]),
            ),
            r(
                "disk_io_read_mode",
                "Disk I/O read mode",
                Kind::Select(OS_CACHE),
            ),
            r(
                "disk_io_write_mode",
                "Disk I/O write mode",
                Kind::Select(OS_CACHE),
            ),
            r(
                "save_resume_data_interval",
                "Save resume data interval (minutes)",
                N1,
            ),
            r(
                "resume_data_storage_type",
                "Resume data storage type",
                Kind::Select(&[(0, "Legacy (fastresume files)"), (1, "SQLite database")]),
            ),
            r(
                "torrent_content_remove_option",
                "Torrent content remove option",
                Kind::Select(&[(0, "Delete"), (1, "Move to Trash")]),
            ),
        ],
    ),
    (
        "Network Buffers",
        &[
            r("send_buffer_watermark", "Send buffer watermark (KiB)", N0),
            r(
                "send_buffer_low_watermark",
                "Send buffer low watermark (KiB)",
                N0,
            ),
            r(
                "send_buffer_watermark_factor",
                "Send buffer watermark factor (%)",
                N0,
            ),
            r(
                "socket_send_buffer_size",
                "Socket send buffer size (bytes, 0=OS default)",
                N0,
            ),
            r(
                "socket_receive_buffer_size",
                "Socket receive buffer size (bytes, 0=OS default)",
                N0,
            ),
            r("socket_backlog_size", "Socket backlog size", N1),
        ],
    ),
    (
        "Connections",
        &[
            r("connection_speed", "Outgoing connections per second", N0),
            r(
                "utp_tcp_mixed_mode",
                "uTP/TCP mixed mode",
                Kind::Select(&[(0, "Prefer TCP"), (1, "Peer Proportional")]),
            ),
            r(
                "upload_slots_behavior",
                "Upload slots behavior",
                Kind::Select(&[(0, "Fixed Slots"), (1, "Upload Rate Based")]),
            ),
            r(
                "upload_choking_algorithm",
                "Upload choking algorithm",
                Kind::Select(&[(0, "Round Robin"), (1, "Fastest Upload"), (2, "Anti Leech")]),
            ),
            r(
                "request_queue_size",
                "Max outstanding requests to a peer",
                N1,
            ),
            r(
                "max_concurrent_http_announces",
                "Max concurrent HTTP announces",
                N0,
            ),
            r("stop_tracker_timeout", "Stop tracker timeout (seconds)", N0),
            r(
                "peer_tos",
                "Type of service (ToS) for peer connections",
                Kind::Num(Some(0), Some(255)),
            ),
            r("peer_turnover", "Peer turnover disconnect percentage", N0),
            r(
                "peer_turnover_cutoff",
                "Peer turnover threshold percentage",
                N0,
            ),
            r(
                "peer_turnover_interval",
                "Peer turnover interval (seconds)",
                N0,
            ),
            r(
                "dht_bootstrap_nodes",
                "DHT bootstrap nodes",
                tx("host:port (comma-separated)"),
            ),
            r(
                "idn_support_enabled",
                "Support internationalized domain names (IDN)",
                T,
            ),
            r(
                "enable_multi_connections_from_same_ip",
                "Allow multiple connections from the same IP",
                T,
            ),
        ],
    ),
    (
        "Security",
        &[
            r(
                "validate_https_tracker_certificate",
                "Validate HTTPS tracker certificates",
                T,
            ),
            r("ssrf_mitigation", "SSRF mitigation", T),
            r(
                "block_peers_on_privileged_ports",
                "Block peers on privileged ports (< 1024)",
                T,
            ),
            r("enable_embedded_tracker", "Enable embedded tracker", T),
            w(
                &["enable_embedded_tracker"],
                "embedded_tracker_port",
                "Embedded tracker port",
                PORT,
            ),
            w(
                &["enable_embedded_tracker"],
                "embedded_tracker_port_forwarding",
                "Enable port forwarding for embedded tracker",
                T,
            ),
        ],
    ),
    (
        "Performance",
        &[
            r("bdecode_depth_limit", "Bencoding depth limit", N1),
            r("bdecode_token_limit", "Bencoding token limit", N1),
            r(
                "recheck_completed_torrents",
                "Recheck completed torrents on startup",
                T,
            ),
            r(
                "resolve_peer_countries",
                "Resolve peer countries (flag display)",
                T,
            ),
            r(
                "reannounce_when_address_changed",
                "Reannounce to all trackers when IP/port changes",
                T,
            ),
            r(
                "memory_working_set_limit",
                "Physical memory usage limit (MiB, 0=disabled)",
                N0,
            ),
            r("performance_warning", "Log performance warnings", T),
        ],
    ),
];

const RSS: &[Section] = &[
    (
        "RSS Feed Settings",
        &[
            r("rss_processing_enabled", "Enable RSS feed processing", T),
            w(
                &["rss_processing_enabled"],
                "rss_refresh_interval",
                "Refresh interval (minutes)",
                Kind::Num(Some(5), None),
            ),
            w(
                &["rss_processing_enabled"],
                "rss_max_articles_per_feed",
                "Max articles per feed",
                N1,
            ),
            w(
                &["rss_processing_enabled"],
                "rss_fetch_delay",
                "Same-host fetch delay (seconds)",
                N0,
            ),
        ],
    ),
    (
        "Auto-downloading",
        &[
            r(
                "rss_auto_downloading_enabled",
                "Enable auto-downloading from RSS",
                T,
            ),
            w(
                &["rss_auto_downloading_enabled"],
                "rss_download_repack_proper_episodes",
                "Prefer repack/proper episodes",
                T,
            ),
            w(
                &["rss_auto_downloading_enabled"],
                "rss_smart_episode_filters",
                "Smart episode filters (one per line)",
                Kind::Area(4, "", "e.g. |720p to only download 720p releases"),
            ),
        ],
    ),
];

const WEBUI: &[Section] = &[
    (
        "Listening",
        &[
            r("web_ui_address", "IP address", tx("* (all interfaces)")),
            r("web_ui_port", "Port", PORT),
            r("web_ui_upnp", "Use UPnP to forward port", T),
            r("use_https", "Use HTTPS", T),
            w(
                &["use_https"],
                "web_ui_https_cert_path",
                "SSL certificate path",
                TX,
            ),
            w(&["use_https"], "web_ui_https_key_path", "SSL key path", TX),
        ],
    ),
    (
        "Authentication",
        &[
            r("web_ui_username", "Username", TX),
            r(
                "bypass_local_auth",
                "Bypass authentication for localhost (127.0.0.1)",
                T,
            ),
            r(
                "bypass_auth_subnet_whitelist_enabled",
                "Bypass authentication for whitelisted subnets",
                T,
            ),
            w(
                &["bypass_auth_subnet_whitelist_enabled"],
                "bypass_auth_subnet_whitelist",
                "Whitelisted subnets (comma-separated)",
                tx("192.168.1.0/24, ..."),
            ),
            r(
                "web_ui_max_auth_fail_count",
                "Max authentication failures before ban",
                N0,
            ),
            r("web_ui_ban_duration", "IP ban duration (seconds)", N0),
            r("web_ui_session_timeout", "Session timeout (seconds)", N0),
        ],
    ),
    (
        "Security",
        &[
            r(
                "web_ui_clickjacking_protection_enabled",
                "Enable clickjacking protection",
                T,
            ),
            r(
                "web_ui_csrf_protection_enabled",
                "Enable CSRF protection",
                T,
            ),
            r(
                "web_ui_secure_cookie_enabled",
                "Mark cookie Secure (HTTPS only)",
                T,
            ),
            r(
                "web_ui_host_header_validation_enabled",
                "Enable host header validation",
                T,
            ),
            w(
                &["web_ui_host_header_validation_enabled"],
                "web_ui_domain_list",
                "Allowed domains (comma-separated)",
                TX,
            ),
            r(
                "web_ui_reverse_proxy_enabled",
                "Enable reverse proxy support",
                T,
            ),
            w(
                &["web_ui_reverse_proxy_enabled"],
                "web_ui_reverse_proxies_list",
                "Trusted reverse proxies (comma-separated)",
                TX,
            ),
            r(
                "web_ui_use_custom_http_headers_enabled",
                "Add custom HTTP headers",
                T,
            ),
            w(
                &["web_ui_use_custom_http_headers_enabled"],
                "web_ui_custom_http_headers",
                "Custom HTTP headers (one per line)",
                Kind::Area(4, "", ""),
            ),
        ],
    ),
    (
        "Alternative UI",
        &[
            r("alternative_webui_enabled", "Use alternative WebUI", T),
            w(
                &["alternative_webui_enabled"],
                "alternative_webui_path",
                "Alternative WebUI path",
                TX,
            ),
        ],
    ),
    (
        "Dynamic DNS",
        &[
            r("dyndns_enabled", "Enable Dynamic DNS", T),
            w(
                &["dyndns_enabled"],
                "dyndns_service",
                "Service",
                Kind::Select(&[(0, "DynDNS"), (1, "No-IP")]),
            ),
            w(&["dyndns_enabled"], "dyndns_domain", "Domain name", TX),
            w(&["dyndns_enabled"], "dyndns_username", "Username", TX),
            w(
                &["dyndns_enabled"],
                "dyndns_password",
                "Password",
                Kind::Password,
            ),
        ],
    ),
];

const TABS: &[(&str, &str, &[Section])] = &[
    ("downloads", "Downloads", DOWNLOADS),
    ("connection", "Connection", CONNECTION),
    ("speed", "Speed", SPEED),
    ("bittorrent", "BitTorrent", BITTORRENT),
    ("queue", "Queue", QUEUE),
    ("privacy", "Privacy", PRIVACY),
    ("advanced", "Advanced", ADVANCED),
    ("rss", "RSS", RSS),
    ("webui", "WebUI", WEBUI),
    ("interface", "Interface", &[]),
];

/// Every preference a tab's rows edit (a time row edits its hour and its minute).
fn tab_fields(tab: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    for (id, _, sections) in TABS {
        if *id != tab {
            continue;
        }
        for (_, rows) in sections.iter() {
            for row in rows.iter() {
                out.push(row.key);
                if let Kind::Time(minute) = row.kind {
                    out.push(minute);
                }
            }
        }
    }
    out
}

fn on(prefs: &Value, key: &str) -> bool {
    match &prefs[key] {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        _ => false,
    }
}

const CONTROL: &str = "rounded-md border border-border bg-card px-3 py-1.5 text-sm focus:outline-none focus:ring-1 focus:ring-primary disabled:opacity-50 disabled:cursor-not-allowed";
const AREA: &str = "w-full rounded-md border border-border bg-card px-3 py-2 text-sm font-mono focus:outline-none focus:ring-1 focus:ring-primary resize-y";

pub fn toggle(checked: bool, set: impl Fn(bool) + 'static) -> impl IntoView {
    view! {
        <button
            type="button"
            role="switch"
            aria-checked=checked.to_string()
            on:click=move |_| set(!checked)
            class=format!("relative inline-flex h-6 w-11 items-center rounded-full transition-colors focus:outline-none focus:ring-2 focus:ring-primary focus:ring-offset-2 disabled:opacity-50 disabled:cursor-not-allowed {}", if checked { "bg-primary" } else { "bg-muted" })
        >
            <span class=format!("inline-block h-4 w-4 transform rounded-full bg-white transition-transform {}", if checked { "translate-x-6" } else { "translate-x-1" })></span>
        </button>
    }
}

pub fn setting_row(label: &'static str, desc: &'static str, control: AnyView) -> impl IntoView {
    view! {
        <div class="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 py-3 border-b border-border last:border-0">
            <div class="mr-4 min-w-0">
                <span class="text-sm font-medium">{label}</span>
                {(!desc.is_empty()).then(|| view! { <p class="text-xs text-muted-foreground mt-0.5">{desc}</p> })}
            </div>
            <div class="flex-shrink-0">{control}</div>
        </div>
    }
}

pub fn section_card(title: &'static str, body: AnyView) -> impl IntoView {
    view! {
        <section class="rounded-lg border border-border bg-card p-6 space-y-0">
            {(!title.is_empty()).then(|| view! { <h2 class="text-base font-semibold mb-4">{title}</h2> })}
            {body}
        </section>
    }
}

fn get_value(current: RwSignal<Option<Value>>, key: &'static str) -> Value {
    current.with(|c| c.as_ref().map(|c| c[key].clone()).unwrap_or(Value::Null))
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

pub fn toggle_live(checked: Signal<bool>, set: impl Fn(bool) + 'static) -> impl IntoView {
    view! {
        <button
            type="button"
            role="switch"
            aria-checked=move || checked.get().to_string()
            on:click=move |_| set(!checked.get_untracked())
            class=move || format!("relative inline-flex h-6 w-11 items-center rounded-full transition-colors focus:outline-none focus:ring-2 focus:ring-primary focus:ring-offset-2 disabled:opacity-50 disabled:cursor-not-allowed {}", if checked.get() { "bg-primary" } else { "bg-muted" })
        >
            <span class=move || format!("inline-block h-4 w-4 transform rounded-full bg-white transition-transform {}", if checked.get() { "translate-x-6" } else { "translate-x-1" })></span>
        </button>
    }
}

/// One row's control. Values are read live, so typing never redraws the tab.
fn control(row: Row, current: RwSignal<Option<Value>>, show_password: RwSignal<bool>) -> AnyView {
    let key = row.key;
    let set = move |v: Value| {
        current.update(|c| {
            if let Some(c) = c {
                c[key] = v
            }
        })
    };
    let shown = move || value_text(&get_value(current, key));
    let number = move |min: Option<i64>, max: Option<i64>| {
        view! {
            <input
                type="number"
                prop:value=shown
                min=min.map(|m| m.to_string())
                max=max.map(|m| m.to_string())
                on:input=move |ev| { if let Ok(n) = event_target_value(&ev).trim().parse::<i64>() { set(json!(n)) } }
                class=format!("w-28 {CONTROL}")
            />
        }
    };
    match row.kind {
        Kind::Toggle => toggle_live(Signal::derive(move || current.with(|c| c.as_ref().is_some_and(|c| on(c, key)))), move |b| set(json!(b))).into_any(),
        Kind::Num(min, max) => number(min, max).into_any(),
        Kind::Ratio => view! {
            <input type="number" step="0.01" min="0" prop:value=shown
                on:input=move |ev| { if let Ok(n) = event_target_value(&ev).trim().parse::<f64>() { set(json!(n)) } }
                class="w-28 rounded-md border border-border bg-card px-3 py-1.5 text-sm focus:outline-none focus:ring-1 focus:ring-primary" />
        }
            .into_any(),
        Kind::Text(ph, width) => view! { <input type="text" prop:value=shown placeholder=ph on:input=move |ev| set(json!(event_target_value(&ev))) class=format!("{CONTROL} {width}") /> }.into_any(),
        Kind::Password => view! { <input type="password" prop:value=shown on:input=move |ev| set(json!(event_target_value(&ev))) class=format!("{CONTROL} w-64") /> }.into_any(),
        Kind::ProxyPassword => view! {
            <div class="flex items-center gap-2">
                <input type=move || if show_password.get() { "text" } else { "password" } prop:value=shown on:input=move |ev| set(json!(event_target_value(&ev))) class=format!("{CONTROL} w-64") />
                <button type="button" on:click=move |_| show_password.update(|s| *s = !*s) class="rounded-md border border-border px-2 py-1.5 text-xs hover:bg-accent">{move || if show_password.get() { "Hide" } else { "Show" }}</button>
            </div>
        }
            .into_any(),
        Kind::Select(options) => view! {
            <select prop:value=shown on:change=move |ev| { if let Ok(n) = event_target_value(&ev).parse::<i64>() { set(json!(n)) } } class=CONTROL>
                {options.iter().map(|(v, l)| view! { <option value=v.to_string() selected=move || shown() == v.to_string()>{*l}</option> }).collect_view()}
            </select>
        }
            .into_any(),
        Kind::SelectText(options) => view! {
            <select prop:value=shown on:change=move |ev| set(json!(event_target_value(&ev))) class=CONTROL>
                {options.iter().map(|(v, l)| view! { <option value=*v selected=move || shown() == *v>{*l}</option> }).collect_view()}
            </select>
        }
            .into_any(),
        Kind::Time(minute_key) => view! {
            <input type="time"
                prop:value=move || format!("{:02}:{:02}", get_value(current, key).as_i64().unwrap_or(0), get_value(current, minute_key).as_i64().unwrap_or(0))
                on:input=move |ev| {
                    let v = event_target_value(&ev);
                    let mut parts = v.split(':').map(|p| p.parse::<i64>());
                    if let Some(Ok(h)) = parts.next() { set(json!(h)) }
                    if let Some(Ok(m)) = parts.next() { current.update(|c| if let Some(c) = c { c[minute_key] = json!(m) }) }
                }
                class="rounded-md border border-border bg-card px-3 py-1.5 text-sm focus:outline-none focus:ring-1 focus:ring-primary" />
        }
            .into_any(),
        Kind::Port => view! {
            <div class="flex items-center gap-2">
                {number(Some(1024), Some(65535))}
                <button type="button" on:click=move |_| set(json!(1024 + (js_random() * (65535.0 - 1024.0)) as i64)) class="rounded-md border border-border px-3 py-1.5 text-sm hover:bg-accent">"Randomize"</button>
            </div>
        }
            .into_any(),
        Kind::Area(..) => ().into_any(),
    }
}
fn js_random() -> f64 {
    #[cfg(feature = "hydrate")]
    {
        js_sys::Math::random()
    }
    #[cfg(not(feature = "hydrate"))]
    {
        0.5
    }
}

fn render_sections(
    sections: &'static [Section],
    prefs: Value,
    current: RwSignal<Option<Value>>,
    show_password: RwSignal<bool>,
) -> impl IntoView {
    view! {
        <div class="space-y-6">
            {sections.iter().map(|(title, rows)| {
                let body = rows.iter().filter(|row| row.when.iter().all(|k| on(&prefs, k))).map(|row| {
                    let row = *row;
                    if let Kind::Area(rows_n, ph, hint) = row.kind {
                        let key = row.key;
                        let value = move || value_text(&get_value(current, key));
                        view! {
                            <div class="py-2">
                                <label class=if hint.is_empty() { "block text-sm font-medium mb-2" } else { "block text-sm font-medium mb-1" }>{row.label}</label>
                                {(!hint.is_empty()).then(|| view! { <p class="text-xs text-muted-foreground mb-2">{hint}</p> })}
                                <textarea rows=rows_n placeholder=ph class=AREA prop:value=value on:input=move |ev| { let v = event_target_value(&ev); current.update(|c| if let Some(c) = c { c[key] = json!(v) }) }></textarea>
                            </div>
                        }
                            .into_any()
                    } else {
                        setting_row(row.label, row.desc, control(row, current, show_password)).into_any()
                    }
                }).collect_view().into_any();
                section_card(title, body)
            }).collect_view()}
        </div>
    }
}

const COLUMNS: &[(&str, &str)] = &[
    ("name", "Name"),
    ("state", "Status"),
    ("size", "Size"),
    ("progress", "Progress"),
    ("dlspeed", "DL Speed"),
    ("upspeed", "UL Speed"),
    ("eta", "ETA"),
    ("ratio", "Ratio"),
    ("num_seeds", "Seeds"),
    ("num_leechs", "Peers"),
    ("added_on", "Added"),
    ("category", "Category"),
    ("tags", "Tags"),
    ("save_path", "Save Path"),
    ("completion_on", "Completed"),
    ("time_active", "Time Active"),
    ("uploaded", "Upload Total"),
    ("downloaded", "Download Total"),
    ("availability", "Availability"),
];
const UI_KEY: &str = "unified-torrent-prefs";

fn default_ui() -> Value {
    json!({
        "visibleColumns": ["name", "state", "size", "progress", "dlspeed", "upspeed", "eta", "ratio"],
        "columnOrder": COLUMNS.iter().map(|c| c.0).collect::<Vec<_>>(),
        "sortColumn": "added_on", "sortReverse": true, "rowsPerPage": 50, "refreshInterval": 2000,
        "confirmDelete": true, "confirmDeleteFiles": true, "showSpeedInToolbar": true,
        "dateFormat": "relative", "defaultFilter": "all", "sidebarCollapsed": false,
    })
}

fn load_ui() -> Value {
    let mut out = default_ui();
    if let Some(Value::Object(stored)) =
        crate::browser::load(UI_KEY).and_then(|r| serde_json::from_str::<Value>(&r).ok())
    {
        if let Value::Object(o) = &mut out {
            for (k, v) in stored {
                o.insert(k, v);
            }
        }
    }
    out
}

fn interface_tab(ui: RwSignal<Value>) -> impl IntoView {
    let patch = move |k: &'static str, v: Value| ui.update(|u| u[k] = v);
    let select = move |key: &'static str,
                       options: Vec<(String, String)>,
                       now: String,
                       to: fn(String) -> Value| {
        view! {
        <select on:change=move |ev| patch(key, to(event_target_value(&ev))) class=CONTROL>
            {options.into_iter().map(|(v, l)| { let sel = v == now; view! { <option value=v selected=sel>{l}</option> } }).collect_view()}
        </select>
    }
        .into_any()
    };
    move || {
        let u = ui.get();
        let visible: Vec<String> = u["visibleColumns"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let opts = |l: &[(&str, &str)]| {
            l.iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect::<Vec<_>>()
        };
        let rows = match &u["rowsPerPage"] {
            Value::String(s) => s.clone(),
            v => v.as_i64().unwrap_or(50).to_string(),
        };
        let columns = view! {
            <div class="grid grid-cols-2 gap-2 py-2">
                {COLUMNS.iter().map(|(key, label)| {
                    let checked = visible.iter().any(|c| c == key);
                    view! {
                        <label class="flex items-center gap-2 text-sm cursor-pointer select-none">
                            <input type="checkbox" prop:checked=checked class="rounded border-border accent-primary"
                                on:change=move |_| ui.update(|u| {
                                    let mut list: Vec<Value> = u["visibleColumns"].as_array().cloned().unwrap_or_default();
                                    if list.iter().any(|c| c == key) { list.retain(|c| c != key) } else { list.push(json!(key)) }
                                    u["visibleColumns"] = Value::Array(list);
                                }) />
                            {*label}
                        </label>
                    }
                }).collect_view()}
            </div>
        };
        view! {
            <div class="space-y-6">
                {section_card("Visible Columns", columns.into_any())}
                {section_card("Sorting", view! {
                    {setting_row("Default sort column", "", select("sortColumn", opts(COLUMNS), u["sortColumn"].as_str().unwrap_or("added_on").to_owned(), |v| json!(v)))}
                    {setting_row("Default sort direction", "", select("sortReverse", opts(&[("asc", "Ascending"), ("desc", "Descending")]), if u["sortReverse"].as_bool() == Some(true) { "desc".into() } else { "asc".into() }, |v| json!(v == "desc")))}
                }.into_any())}
                {section_card("Display", view! {
                    {setting_row("Rows per page", "", select("rowsPerPage", opts(&[("25", "25"), ("50", "50"), ("100", "100"), ("all", "All")]), rows, |v| if v == "all" { json!("all") } else { json!(v.parse::<i64>().unwrap_or(50)) }))}
                    {setting_row("Refresh interval", "", select("refreshInterval", opts(&[("1000", "1 second"), ("2000", "2 seconds"), ("5000", "5 seconds"), ("10000", "10 seconds")]), u["refreshInterval"].as_i64().unwrap_or(2000).to_string(), |v| json!(v.parse::<i64>().unwrap_or(5000))))}
                    {setting_row("Date format", "", select("dateFormat", opts(&[("relative", "Relative (2 hours ago)"), ("absolute", "Absolute (2026-05-25 14:30)")]), u["dateFormat"].as_str().unwrap_or("relative").to_owned(), |v| json!(v)))}
                    {setting_row("Show speed in toolbar", "", toggle(u["showSpeedInToolbar"].as_bool().unwrap_or(true), move |b| patch("showSpeedInToolbar", json!(b))).into_any())}
                }.into_any())}
                {section_card("Confirmations", view! {
                    {setting_row("Confirm before deleting torrents", "", toggle(u["confirmDelete"].as_bool().unwrap_or(true), move |b| patch("confirmDelete", json!(b))).into_any())}
                    {setting_row("Confirm before deleting files", "", toggle(u["confirmDeleteFiles"].as_bool().unwrap_or(true), move |b| patch("confirmDeleteFiles", json!(b))).into_any())}
                }.into_any())}
            </div>
        }
    }
}

#[component]
pub fn TorrentSettings() -> impl IntoView {
    let tab = RwSignal::new("downloads");
    let original = RwSignal::new(None::<Value>);
    let current = RwSignal::new(None::<Value>);
    let loading = RwSignal::new(true);
    let error = RwSignal::new(None::<String>);
    let saving = RwSignal::new(false);
    let save_error = RwSignal::new(None::<String>);
    let saved = RwSignal::new(false);
    let ui = RwSignal::new(default_ui());
    let ui_saved = RwSignal::new(default_ui());
    let show_password = RwSignal::new(false);

    let fetch = move || {
        loading.set(true);
        error.set(None);
        leptos::task::spawn_local(async move {
            match api::get::<Value>("/api/qbit/app/preferences").await {
                Ok(p) => {
                    original.set(Some(p.clone()));
                    current.set(Some(p));
                }
                Err(e) => error.set(Some(if e.status > 0 {
                    format!("HTTP {}", e.status)
                } else {
                    e.to_string()
                })),
            }
            loading.set(false);
        });
    };
    Effect::new(move |started: Option<()>| {
        if started.is_none() {
            let loaded = load_ui();
            ui.set(loaded.clone());
            ui_saved.set(loaded);
            fetch();
        }
    });
    // Saved in another tab: take it over, unless this one has changes waiting to be saved.
    #[cfg(feature = "hydrate")]
    {
        let handle = window_event_listener_untyped("storage", move |_| {
            let loaded = load_ui();
            if ui.get_untracked() == ui_saved.get_untracked() {
                ui.set(loaded.clone());
            }
            ui_saved.set(loaded);
        });
        on_cleanup(move || handle.remove());
    }

    let dirty = move |id: &str| -> bool {
        if id == "interface" {
            return ui.with(|u| ui_saved.with(|s| u != s));
        }
        current.with(|c| {
            original.with(|o| match (c, o) {
                (Some(c), Some(o)) => tab_fields(id).iter().any(|f| c[*f] != o[*f]),
                _ => false,
            })
        })
    };
    let flash = move || {
        saved.set(true);
        crate::browser::after(2000, move || {
            let _ = saved.try_set(false);
        });
    };
    let save = move || {
        let id = tab.get_untracked();
        if id == "interface" {
            let u = ui.get_untracked();
            crate::browser::save(UI_KEY, &u.to_string());
            ui_saved.set(u);
            flash();
            return;
        }
        let (Some(c), Some(o)) = (current.get_untracked(), original.get_untracked()) else {
            return;
        };
        let mut diff = Map::new();
        for f in tab_fields(id) {
            if c[f] != o[f] {
                diff.insert(f.to_owned(), c[f].clone());
            }
        }
        if diff.is_empty() {
            return;
        }
        saving.set(true);
        save_error.set(None);
        saved.set(false);
        leptos::task::spawn_local(async move {
            let body = Value::Object(diff.clone()).to_string();
            match api::post_form("/api/qbit/app/setPreferences", vec![("json", body)]).await {
                Ok(_) => {
                    original.update(|o| {
                        if let Some(o) = o {
                            for (k, v) in diff {
                                o[k.as_str()] = v;
                            }
                        }
                    });
                    flash();
                }
                Err(e) => save_error.set(Some(if e.status > 0 {
                    format!("HTTP {}", e.status)
                } else {
                    e.to_string()
                })),
            }
            saving.set(false);
        });
    };
    let reset = move || {
        let id = tab.get_untracked();
        if id == "interface" {
            ui.set(ui_saved.get_untracked());
            return;
        }
        let Some(o) = original.get_untracked() else {
            return;
        };
        current.update(|c| {
            if let Some(c) = c {
                for f in tab_fields(id) {
                    c[f] = o[f].clone();
                }
            }
        });
    };
    let shape = Memo::new(move |_| {
        let id = tab.get();
        current.with(|c| {
            let Some(c) = c else { return None };
            let sections = TABS.iter().find(|t| t.0 == id).map(|t| t.2).unwrap_or(&[]);
            Some(
                sections
                    .iter()
                    .flat_map(|(_, rows)| rows.iter())
                    .map(|r| r.when.iter().all(|k| on(c, k)))
                    .collect::<Vec<_>>(),
            )
        })
    });

    view! {
        <div class="space-y-4">
            <div class="flex gap-1 border-b border-border mb-6 overflow-x-auto">
                {TABS.iter().map(|(id, label, _)| {
                    let id = *id;
                    view! {
                        <button on:click=move |_| tab.set(id) class=move || format!("px-4 py-2 text-sm font-medium whitespace-nowrap border-b-2 -mb-px transition-colors {}", if tab.get() == id { "border-primary text-primary" } else { "border-transparent text-muted-foreground hover:text-foreground" })>
                            {*label}
                            <Show when=move || dirty(id)><span class="ml-1.5 inline-block h-1.5 w-1.5 rounded-full bg-amber-500 align-middle"></span></Show>
                        </button>
                    }
                }).collect_view()}
            </div>
            {move || error.get().map(|e| view! {
                <div class="rounded-lg border border-destructive bg-destructive/10 p-4 flex items-center justify-between">
                    <p class="text-sm text-destructive">{format!("Failed to load preferences: {e}")}</p>
                    <button on:click=move |_| fetch() class="ml-4 rounded-md bg-destructive px-3 py-1.5 text-xs font-medium text-destructive-foreground hover:bg-destructive/90">"Retry"</button>
                </div>
            })}
            {move || save_error.get().map(|e| view! { <div class="rounded-lg border border-destructive bg-destructive/10 p-3"><p class="text-sm text-destructive">{format!("Save failed: {e}")}</p></div> })}
            <Show when=move || saved.get()>
                <div class="rounded-lg border border-green-500 bg-green-500/10 p-3"><p class="text-sm text-green-700 dark:text-green-400">"Settings saved."</p></div>
            </Show>
            {move || {
                let id = tab.get();
                if loading.get() && id != "interface" {
                    return section_card("", (0..8).map(|_| view! {
                        <div class="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 py-3 border-b border-border last:border-0">
                            <div class="h-4 w-48 rounded bg-muted animate-pulse"></div>
                            <div class="h-6 w-11 rounded-full bg-muted animate-pulse"></div>
                        </div>
                    }).collect_view().into_any()).into_any();
                }
                let body = if id == "interface" {
                    interface_tab(ui).into_any()
                } else {
                    // Redraw only when a show-when switch flips, never on typing.
                    shape.track();
                    match (current.get_untracked(), TABS.iter().find(|t| t.0 == id)) {
                        (Some(prefs), Some((_, _, sections))) => render_sections(sections, prefs, current, show_password).into_any(),
                        _ => ().into_any(),
                    }
                };
                let tab_dirty = move || dirty(id);
                view! {
                    {body}
                    {error.get().is_none().then(|| view! {
                        <div class="flex items-center gap-3 mt-6">
                            <button on:click=move |_| save() disabled=move || saving.get() || !tab_dirty() class="flex items-center gap-2 rounded-lg bg-primary px-4 py-2 text-sm font-semibold text-primary-foreground hover:bg-primary/90 disabled:opacity-50 disabled:cursor-not-allowed">
                                {move || if saving.get() { "Saving…" } else { "Save changes" }}
                                {move || (tab_dirty() && !saving.get()).then(|| view! { <span class="inline-block h-1.5 w-1.5 rounded-full bg-amber-300"></span> })}
                            </button>
                            <button on:click=move |_| reset() disabled=move || saving.get() || !tab_dirty() class="rounded-lg border border-border px-4 py-2 text-sm font-medium hover:bg-accent disabled:opacity-50 disabled:cursor-not-allowed">"Reset to saved"</button>
                        </div>
                    })}
                }
                    .into_any()
            }}
        </div>
    }
}
