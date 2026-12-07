//! 3-Edge Docking Layout Engine (Left, Bottom, Right tool stripes + split editor groups
//! + floating/detachable window descriptors).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DockEdge {
    Left,
    Bottom,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolWindowId {
    Project,
    Structure,
    Endpoints,
    Bookmarks,
    BookmarksTodos,
    FindUsages,
    Terminal,
    RunTests,
    Problems,
    Git,
    Database,
    DockerK8s,
    Debug,
    HttpClient,
    GitLab,
    Profiler,
    AiAgents,
    Inspector,
}

impl ToolWindowId {
    pub fn key(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Structure => "structure",
            Self::Endpoints => "endpoints",
            Self::Bookmarks => "bookmarks",
            Self::BookmarksTodos => "todos",
            Self::FindUsages => "usages",
            Self::Terminal => "terminal",
            Self::RunTests => "tests",
            Self::Problems => "problems",
            Self::Git => "git",
            Self::Database => "database",
            Self::DockerK8s => "docker-k8s",
            Self::Debug => "debug",
            Self::HttpClient => "http",
            Self::GitLab => "gitlab",
            Self::Profiler => "profiler",
            Self::AiAgents => "agents",
            Self::Inspector => "inspector",
        }
    }

    pub fn default_edge(self) -> DockEdge {
        match self {
            Self::Project
            | Self::Structure
            | Self::Endpoints
            | Self::Bookmarks
            | Self::BookmarksTodos => DockEdge::Left,
            Self::AiAgents | Self::Inspector => DockEdge::Right,
            _ => DockEdge::Bottom,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitOrientation {
    Single,
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetachedWindowSpec {
    pub id: String,
    pub title: String,
    pub rel_path: Option<String>,
    pub tool_window: Option<ToolWindowId>,
    pub width: u32,
    pub height: u32,
}

/// Complete serializable docking geometry persisted per project.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockLayout {
    pub left_active: Option<ToolWindowId>,
    pub bottom_active: Option<ToolWindowId>,
    pub right_active: Option<ToolWindowId>,
    pub left_width_px: u32,
    pub bottom_height_px: u32,
    pub right_width_px: u32,
    pub editor_split: SplitOrientation,
    pub detached_windows: Vec<DetachedWindowSpec>,
}

impl Default for DockLayout {
    fn default() -> Self {
        Self {
            left_active: Some(ToolWindowId::Project),
            bottom_active: Some(ToolWindowId::Terminal),
            right_active: None,
            left_width_px: 270,
            bottom_height_px: 230,
            right_width_px: 310,
            editor_split: SplitOrientation::Single,
            detached_windows: Vec::new(),
        }
    }
}

/// Computed rectangle in logical UI coordinates for layout & headless snapshot rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputedWorkbenchGeometry {
    pub topbar: LayoutRect,
    pub left_dock: Option<LayoutRect>,
    pub editor_primary: LayoutRect,
    pub editor_secondary: Option<LayoutRect>,
    pub right_dock: Option<LayoutRect>,
    pub bottom_dock: Option<LayoutRect>,
    pub statusbar: LayoutRect,
}

impl DockLayout {
    pub fn toggle_tool(&mut self, tool: ToolWindowId) {
        let slot = match tool.default_edge() {
            DockEdge::Left => &mut self.left_active,
            DockEdge::Bottom => &mut self.bottom_active,
            DockEdge::Right => &mut self.right_active,
        };
        if *slot == Some(tool) {
            *slot = None;
        } else {
            *slot = Some(tool);
        }
    }

    pub fn detach_file_window(&mut self, rel_path: &str) {
        self.detached_windows.push(DetachedWindowSpec {
            id: format!("detached-{}", self.detached_windows.len() + 1),
            title: rel_path.to_string(),
            rel_path: Some(rel_path.to_string()),
            tool_window: None,
            width: 960,
            height: 700,
        });
    }

    /// Computes exact non-overlapping layout rectangles for a viewport of `(viewport_w, viewport_h)`.
    pub fn compute_geometry(&self, viewport_w: u32, viewport_h: u32) -> ComputedWorkbenchGeometry {
        let top_h = 40u32.min(viewport_h);
        let status_h = 26u32.min(viewport_h.saturating_sub(top_h));
        let body_y = top_h;
        let body_h = viewport_h.saturating_sub(top_h + status_h);

        let left_w = if self.left_active.is_some() {
            self.left_width_px.min(viewport_w / 3)
        } else {
            0
        };
        let right_w = if self.right_active.is_some() {
            self.right_width_px.min(viewport_w / 3)
        } else {
            0
        };
        let bottom_h = if self.bottom_active.is_some() {
            self.bottom_height_px.min(body_h / 2)
        } else {
            0
        };

        let center_x = left_w;
        let center_w = viewport_w.saturating_sub(left_w + right_w);
        let editor_h = body_h.saturating_sub(bottom_h);

        let (editor_primary, editor_secondary) = match self.editor_split {
            SplitOrientation::Single => (
                LayoutRect {
                    x: center_x,
                    y: body_y,
                    width: center_w,
                    height: editor_h,
                },
                None,
            ),
            SplitOrientation::Vertical => {
                let half = center_w / 2;
                (
                    LayoutRect {
                        x: center_x,
                        y: body_y,
                        width: half,
                        height: editor_h,
                    },
                    Some(LayoutRect {
                        x: center_x + half,
                        y: body_y,
                        width: center_w - half,
                        height: editor_h,
                    }),
                )
            }
            SplitOrientation::Horizontal => {
                let half = editor_h / 2;
                (
                    LayoutRect {
                        x: center_x,
                        y: body_y,
                        width: center_w,
                        height: half,
                    },
                    Some(LayoutRect {
                        x: center_x,
                        y: body_y + half,
                        width: center_w,
                        height: editor_h - half,
                    }),
                )
            }
        };

        ComputedWorkbenchGeometry {
            topbar: LayoutRect {
                x: 0,
                y: 0,
                width: viewport_w,
                height: top_h,
            },
            left_dock: if left_w > 0 {
                Some(LayoutRect {
                    x: 0,
                    y: body_y,
                    width: left_w,
                    height: body_h,
                })
            } else {
                None
            },
            editor_primary,
            editor_secondary,
            right_dock: if right_w > 0 {
                Some(LayoutRect {
                    x: center_x + center_w,
                    y: body_y,
                    width: right_w,
                    height: body_h,
                })
            } else {
                None
            },
            bottom_dock: if bottom_h > 0 {
                Some(LayoutRect {
                    x: center_x,
                    y: body_y + editor_h,
                    width: center_w,
                    height: bottom_h,
                })
            } else {
                None
            },
            statusbar: LayoutRect {
                x: 0,
                y: viewport_h.saturating_sub(status_h),
                width: viewport_w,
                height: status_h,
            },
        }
    }
}
