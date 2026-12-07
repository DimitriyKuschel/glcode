//! Clean-room geometric vector SVG icon set for GLCode.
//! All paths are original 16x16 stroke-based vector icons — zero third-party or JetBrains assets.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconId {
    Folder,
    FileCode,
    Search,
    Play,
    Bug,
    GitBranch,
    Terminal,
    Database,
    Container,
    Cluster,
    Sparkles,
    AlertTriangle,
    CheckCircle,
    Settings,
    Globe,
    Layers,
    Flame,
    Shield,
    Close,
    ChevronDown,
    ChevronRight,
    Minus,
    Refresh,
    Check,
    History,
    Scissors,
    Copy,
    Paste,
    Trash,
    Pencil,
    FilePlus,
    FolderPlus,
    ExternalLink,
    Plus,
    Crosshair,
    CollapseAll,
    Bookmark,
    Lightbulb,
    Wrench,
    SplitVertical,
    SplitHorizontal,
    Minimap,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    ListTree,
    GitCommit,
    GitMerge,
    GitPush,
    GitPull,
    GitFetch,
    GitTag,
    GitStash,
    GitDiff,
    Star,
    Cloud,
    Undo,
    Filter,
    Pin,
    Hammer,
    Stop,
    Sliders,
    Table,
    Key,
    Columns,
    Eye,
    Download,
    Plug,
    Diagram,
    Memory,
    Puzzle,
}

impl IconId {
    /// Returns a crisp, clean-room 16x16 SVG string tinted with `stroke_hex`.
    pub fn svg(self, stroke_hex: &str) -> String {
        let body = match self {
            Self::Folder => r#"<path d="M2 4h4l2 2h6v7H2z"/>"#,
            Self::FileCode => {
                r#"<path d="M4 2h6l3 3v9H4z"/><path d="M7 8l-1.5 1.5L7 11M10 8l1.5 1.5L10 11"/>"#
            }
            Self::Search => r#"<circle cx="7" cy="7" r="4.5"/><path d="M10.5 10.5L14 14"/>"#,
            Self::Play => r#"<polygon points="4,2.5 13.5,8 4,13.5"/>"#,
            Self::Bug => {
                r#"<ellipse cx="8" cy="9" rx="3.5" ry="4.5"/><path d="M5 6l-2-1.5M11 6l2-1.5M4.5 9H2M11.5 9H14M5 12l-2 1.5M11 12l2 1.5"/>"#
            }
            Self::GitBranch => {
                r#"<circle cx="5" cy="4" r="1.5"/><circle cx="11" cy="5" r="1.5"/><circle cx="5" cy="12" r="1.5"/><path d="M5 5.5v5M11 6.5c0 2.5-6 1.5-6 4"/>"#
            }
            Self::Terminal => {
                r#"<rect x="2" y="3" width="12" height="10" rx="1.5"/><path d="M5 6.5L7.5 8.5L5 10.5M8.5 10.5h2.5"/>"#
            }
            Self::Database => {
                r#"<ellipse cx="8" cy="4" rx="5" ry="2"/><path d="M3 4v8c0 1.1 2.2 2 5 2s5-.9 5-2V4M3 8c0 1.1 2.2 2 5 2s5-.9 5-2"/>"#
            }
            Self::Container => {
                r#"<rect x="2" y="5" width="12" height="7" rx="1"/><path d="M5 5v7M8 5v7M11 5v7"/>"#
            }
            Self::Cluster => {
                r#"<polygon points="8,2 13.5,5 13.5,11 8,14 2.5,11 2.5,5"/><circle cx="8" cy="8" r="2"/>"#
            }
            Self::Sparkles => {
                r#"<path d="M8 2l1.4 4.2L13.5 8l-4.1 1.4L8 13.5 6.6 9.4 2.5 8l4.1-1.8z"/>"#
            }
            Self::AlertTriangle => {
                r#"<polygon points="8,2.5 14,13 2,13"/><path d="M8 6.5v3M8 11.2v.4"/>"#
            }
            Self::CheckCircle => {
                r#"<circle cx="8" cy="8" r="5.5"/><path d="M5.5 8.2l1.7 1.8 3.5-3.8"/>"#
            }
            Self::Settings => {
                r#"<circle cx="8" cy="8" r="2.2"/><circle cx="8" cy="8" r="5.2" stroke-dasharray="2 2"/>"#
            }
            Self::Globe => {
                r#"<circle cx="8" cy="8" r="5.5"/><ellipse cx="8" cy="8" rx="2.6" ry="5.5"/><path d="M2.5 8h11"/>"#
            }
            Self::Layers => {
                r#"<polygon points="8,2.5 14,5.5 8,8.5 2,5.5"/><path d="M2 8.5L8 11.5L14 8.5M2 11.2L8 14.2L14 11.2"/>"#
            }
            Self::Flame => {
                r#"<path d="M8 2c2.5 2.5 4 4.8 4 7.2a4 4 0 0 1-8 0c0-1.8 1-3.4 2-4.7.2 1.2 1 1.8 1.5 1.8C7.5 4.8 7.6 3.2 8 2z"/>"#
            }
            Self::Shield => r#"<path d="M8 2L13 4v4c0 3.2-2.2 5.2-5 6-2.8-.8-5-2.8-5-6V4z"/>"#,
            Self::Close => r#"<path d="M4.5 4.5l7 7M11.5 4.5l-7 7"/>"#,
            Self::ChevronDown => r#"<path d="M4.5 6.5L8 10l3.5-3.5"/>"#,
            Self::ChevronRight => r#"<path d="M6.5 4.5L10 8l-3.5 3.5"/>"#,
            Self::Minus => r#"<path d="M4 8h8"/>"#,
            Self::Refresh => {
                r#"<path d="M12.5 8a4.5 4.5 0 1 1-1.3-3.2"/><path d="M12 2.5v2.8H9.2"/>"#
            }
            Self::Check => r#"<path d="M3.5 8.5l3 3 6-6.5"/>"#,
            Self::History => r#"<circle cx="8" cy="8" r="5.5"/><path d="M8 5v3.2l2.2 1.4"/>"#,
            Self::Scissors => {
                r#"<circle cx="4.5" cy="11.5" r="2"/><circle cx="11.5" cy="11.5" r="2"/><path d="M6 10L12 2.5M10 10L4 2.5"/>"#
            }
            Self::Copy => {
                r#"<rect x="5.5" y="5.5" width="8" height="8.5" rx="1.2"/><path d="M3.5 10.5h-.3a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1h6.3a1 1 0 0 1 1 1v.5"/>"#
            }
            Self::Paste => {
                r#"<path d="M5.5 3H4a1 1 0 0 0-1 1v9a1 1 0 0 0 1 1h8a1 1 0 0 0 1-1V4a1 1 0 0 0-1-1h-1.5"/><rect x="5.5" y="2" width="5" height="2.4" rx=".8"/><path d="M5.5 8h5M5.5 10.8h3.5"/>"#
            }
            Self::Trash => {
                r#"<path d="M2.5 4.5h11M6 4.5V3h4v1.5M4 4.5l.7 9h6.6l.7-9M6.8 7v4.2M9.2 7v4.2"/>"#
            }
            Self::Pencil => {
                r#"<path d="M10.5 2.8l2.7 2.7L6 12.7 2.8 13.2l.5-3.2z"/><path d="M9.2 4.1l2.7 2.7"/>"#
            }
            Self::FilePlus => {
                r#"<path d="M9 14H4V2h6l3 3v4"/><path d="M12.5 10.5v4M10.5 12.5h4"/>"#
            }
            Self::FolderPlus => {
                r#"<path d="M9 13H2V4h4l2 2h6v3"/><path d="M12.5 10.5v4M10.5 12.5h4"/>"#
            }
            Self::Plus => r#"<path d="M8 3.5v9M3.5 8h9"/>"#,
            Self::Crosshair => {
                r#"<circle cx="8" cy="8" r="4.5"/><circle cx="8" cy="8" r="1.1"/><path d="M8 1.5v2.2M8 12.3v2.2M1.5 8h2.2M12.3 8h2.2"/>"#
            }
            Self::CollapseAll => r#"<path d="M4.5 2.5L8 6l3.5-3.5M4.5 13.5L8 10l3.5 3.5"/>"#,
            Self::ExternalLink => {
                r#"<path d="M12.5 9v3.5a1 1 0 0 1-1 1h-8a1 1 0 0 1-1-1v-8a1 1 0 0 1 1-1H7"/><path d="M9.5 2.5h4v4M13.5 2.5L7.5 8.5"/>"#
            }
            Self::Bookmark => r#"<path d="M4 2.5h8v11.5L8 11l-4 3z"/>"#,
            Self::Lightbulb => {
                r#"<path d="M6 11.5h4M6.5 13.5h3M5.5 9.5C4.3 8.5 3.8 7.3 4 5.8A4 4 0 0 1 12 6c0 1.4-.6 2.6-1.5 3.5l-.5.8H6z"/>"#
            }
            Self::Wrench => {
                r#"<path d="M10.8 2.8a3.2 3.2 0 0 0-3.8 4.4L3 11.2a1.3 1.3 0 0 0 1.8 1.8l4-4a3.2 3.2 0 0 0 4.4-3.8l-1.9 1.9-1.8-1.8z"/>"#
            }
            Self::SplitVertical => {
                r#"<rect x="2" y="2.5" width="12" height="11" rx="1.2"/><path d="M8 2.5v11"/>"#
            }
            Self::SplitHorizontal => {
                r#"<rect x="2" y="2.5" width="12" height="11" rx="1.2"/><path d="M2 8h12"/>"#
            }
            Self::Minimap => {
                r#"<rect x="2" y="2.5" width="12" height="11" rx="1.2"/><path d="M10 2.5v11M11.6 5h1M11.6 7.5h1M11.6 10h1"/>"#
            }
            Self::ArrowLeft => r#"<path d="M12.5 8h-9M7 4.5L3.5 8 7 11.5"/>"#,
            Self::ArrowRight => r#"<path d="M3.5 8h9M9 4.5L12.5 8 9 11.5"/>"#,
            Self::ArrowUp => r#"<path d="M8 12.5v-9M4.5 7L8 3.5 11.5 7"/>"#,
            Self::ArrowDown => r#"<path d="M8 3.5v9M4.5 9L8 12.5 11.5 9"/>"#,
            Self::ListTree => r#"<path d="M3 4h10M5.5 8h7.5M5.5 12h7.5M3 4v8h2.5M3 8h2.5"/>"#,
            Self::GitCommit => r#"<circle cx="8" cy="8" r="2.7"/><path d="M2 8h3.3M10.7 8H14"/>"#,
            Self::GitMerge => {
                r#"<circle cx="4.5" cy="4" r="1.5"/><circle cx="4.5" cy="12" r="1.5"/><circle cx="11.5" cy="11" r="1.5"/><path d="M4.5 5.5v5M4.5 5.5c0 3 4 4.5 5.5 5"/>"#
            }
            Self::GitPush => r#"<path d="M4 12L12 4M7 4h5v5"/>"#,
            Self::GitPull => r#"<path d="M12 4L4 12M4 7v5h5"/>"#,
            Self::GitFetch => r#"<path d="M8 2.5v8M5 7.5L8 10.5l3-3M3 13h10"/>"#,
            Self::GitTag => {
                r#"<path d="M2.5 8.2V3.5a1 1 0 0 1 1-1h4.7l5.3 5.3-4.7 4.7z"/><circle cx="5.5" cy="5.5" r="0.9"/>"#
            }
            Self::GitStash => {
                r#"<rect x="2.5" y="4.5" width="11" height="8.5" rx="1.2"/><path d="M2.5 7.5h11M6.2 10h3.6M5 4.5l1.2-2h3.6l1.2 2"/>"#
            }
            Self::GitDiff => {
                r#"<path d="M4.5 3.5v4M2.5 5.5h4M9.5 10.5h4M2.5 11.5h4M9.5 4.5h4M9.5 7.5h4"/>"#
            }
            Self::Star => {
                r#"<polygon points="8,2 9.8,5.8 14,6.3 10.9,9.2 11.7,13.4 8,11.3 4.3,13.4 5.1,9.2 2,6.3 6.2,5.8"/>"#
            }
            Self::Cloud => {
                r#"<path d="M4.5 12h7.3a2.7 2.7 0 0 0 .4-5.3A4 4 0 0 0 4.6 6a2.8 2.8 0 0 0-.1 6z"/>"#
            }
            Self::Undo => {
                r#"<path d="M4 6.5h5.5a3.5 3.5 0 0 1 0 7H6"/><path d="M6.5 4L4 6.5 6.5 9"/>"#
            }
            Self::Filter => r#"<path d="M2.5 3.5h11l-4.2 5v4l-2.6-1.3V8.5z"/>"#,
            Self::Pin => {
                r#"<path d="M9.5 2.5L13.5 6.5L10 10L10.3 12L9 13.3L6.2 10.5L2.7 14L5.5 10.5L2.7 7.7L4 6.4L6 6.7z"/>"#
            }
            Self::Hammer => {
                r#"<path d="M9.5 3.5l3 3-1.8 1.8-3-3zM8.2 4.8L6.5 3.1a2.5 2.5 0 0 0-3.2.2l1.6 1.6-2.4 2.4M7.7 7.7L3 12.4l1.1 1.1L8.8 8.8"/>"#
            }
            Self::Stop => r#"<rect x="3.5" y="3.5" width="9" height="9" rx="1.4"/>"#,
            Self::Sliders => {
                r#"<path d="M2.5 4.5h1.6M6.9 4.5h6.6M2.5 8h6.6M11.9 8h1.6M2.5 11.5h2.6M7.9 11.5h5.6"/><circle cx="5.5" cy="4.5" r="1.4"/><circle cx="10.5" cy="8" r="1.4"/><circle cx="6.5" cy="11.5" r="1.4"/>"#
            }
            Self::Table => {
                r#"<rect x="2.2" y="2.8" width="11.6" height="10.4" rx="1.2"/><path d="M2.2 6.2h11.6M2.2 9.6h11.6M6.5 6.2v7"/>"#
            }
            Self::Key => {
                r#"<circle cx="5.5" cy="8" r="2.8"/><path d="M8.3 8h5.5M11.6 8v2.2M13.4 8v1.8"/>"#
            }
            Self::Columns => {
                r#"<rect x="2.5" y="3" width="11" height="10" rx="1.2"/><path d="M6.2 3v10M9.8 3v10"/>"#
            }
            Self::Eye => {
                r#"<path d="M1.8 8s2.4-4 6.2-4 6.2 4 6.2 4-2.4 4-6.2 4-6.2-4-6.2-4z"/><circle cx="8" cy="8" r="1.8"/>"#
            }
            Self::Download => r#"<path d="M8 2.5v7.5M5 7.5L8 10.5l3-3M2.8 12.8h10.4"/>"#,
            Self::Plug => {
                r#"<path d="M6 2.5v3M10 2.5v3M4.5 5.5h7v2a3.5 3.5 0 0 1-7 0zM8 11v2.5"/>"#
            }
            Self::Diagram => {
                r#"<rect x="2" y="2.5" width="4.5" height="4" rx=".8"/><rect x="9.5" y="2.5" width="4.5" height="4" rx=".8"/><rect x="5.8" y="9.8" width="4.5" height="3.7" rx=".8"/><path d="M6.5 4.5h3M4.2 6.5v1.8h3.8v1.5M11.8 6.5v1.8H8"/>"#
            }
            Self::Memory => {
                r#"<rect x="3.5" y="3.5" width="9" height="9" rx="1.2"/><rect x="6" y="6" width="4" height="4" rx=".5"/><path d="M6 1.8v1.7M10 1.8v1.7M6 12.5v1.7M10 12.5v1.7M1.8 6h1.7M1.8 10h1.7M12.5 6h1.7M12.5 10h1.7"/>"#
            }
            Self::Puzzle => {
                r#"<path d="M3 5.5A1.5 1.5 0 0 1 4.5 4H6.5a1.5 1.5 0 1 1 3 0H11.5A1.5 1.5 0 0 1 13 5.5V7.5a1.5 1.5 0 1 1 0 3V12.5A1.5 1.5 0 0 1 11.5 14H4.5A1.5 1.5 0 0 1 3 12.5V5.5z"/>"#
            }
        };
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="{stroke_hex}" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round">{body}</svg>"#
        )
    }

    pub fn ascii_glyph(self) -> &'static str {
        match self {
            Self::Folder => "[D]",
            Self::FileCode => "[F]",
            Self::Search => "[?]",
            Self::Play => "[>]",
            Self::Bug => "[B]",
            Self::GitBranch => "[G]",
            Self::Terminal => "[$]",
            Self::Database => "[DB]",
            Self::Container => "[DK]",
            Self::Cluster => "[K8]",
            Self::Sparkles => "[AI]",
            Self::AlertTriangle => "[!]",
            Self::CheckCircle => "[OK]",
            Self::Settings => "[*]",
            Self::Globe => "[HTTP]",
            Self::Layers => "[S]",
            Self::Flame => "[P]",
            Self::Shield => "[T]",
            Self::Close => "[x]",
            Self::ChevronDown => "[v]",
            Self::ChevronRight => "[>>]",
            Self::Minus => "[-]",
            Self::Refresh => "[R]",
            Self::Check => "[+]",
            Self::History => "[H]",
            Self::Scissors => "[X]",
            Self::Copy => "[C]",
            Self::Paste => "[V]",
            Self::Trash => "[DEL]",
            Self::Pencil => "[E]",
            Self::FilePlus => "[F+]",
            Self::FolderPlus => "[D+]",
            Self::ExternalLink => "[^]",
            Self::Plus => "[+]",
            Self::Crosshair => "[o]",
            Self::CollapseAll => "[=]",
            Self::Bookmark => "[BM]",
            Self::Lightbulb => "[!]",
            Self::Wrench => "[RF]",
            Self::SplitVertical => "[|]",
            Self::SplitHorizontal => "[-]",
            Self::Minimap => "[M]",
            Self::ArrowLeft => "[<]",
            Self::ArrowRight => "[>]",
            Self::ArrowUp => "[^]",
            Self::ArrowDown => "[v]",
            Self::ListTree => "[U]",
            Self::GitCommit => "[o]",
            Self::GitMerge => "[M]",
            Self::GitPush => "[^]",
            Self::GitPull => "[v]",
            Self::GitFetch => "[F]",
            Self::GitTag => "[T]",
            Self::GitStash => "[S]",
            Self::GitDiff => "[±]",
            Self::Star => "[*]",
            Self::Cloud => "[C]",
            Self::Undo => "[Z]",
            Self::Filter => "[Y]",
            Self::Pin => "[P]",
            Self::Hammer => "[BLD]",
            Self::Stop => "[STOP]",
            Self::Sliders => "[CFG]",
            Self::Table => "[TBL]",
            Self::Key => "[KEY]",
            Self::Columns => "[COL]",
            Self::Eye => "[VW]",
            Self::Download => "[EXP]",
            Self::Plug => "[CON]",
            Self::Diagram => "[ER]",
            Self::Memory => "[RAM]",
            Self::Puzzle => "[PLG]",
        }
    }
}
