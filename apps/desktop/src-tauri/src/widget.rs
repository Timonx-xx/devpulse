//! Miaomo 桌面状态小组件（v5 浮云 / 吊牌）：
//! - 跨平台（macOS + Windows）无边框、透明、无系统阴影、跳过任务栏的异形悬浮窗
//! - 基于 Rust 命中区（HitRegion）的自适应低耗点击穿透（空白区 100% 穿透，悬停猫身/毛球瞬时接管）
//! - 禁用或隐藏时彻底销毁 WebView 窗口与命中轮询任务，实现零内存/零 CPU 占用
//! - 同步右键原生菜单、系统托盘菜单、macOS 顶部菜单栏与设置页开关

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use devpulse_core::ids::now_ms;
use devpulse_core::acceptance::AcceptanceState;
use devpulse_core::model::{ItemKind, RelayBrief, TaskStatus};
use devpulse_core::store::Store;
use devpulse_runner::engine::EngineEvent;
use serde::{Deserialize, Serialize};
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::window::Color;
use tauri::{AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, PhysicalPosition, State, WebviewUrl, WebviewWindowBuilder};

use crate::{AppState, CmdResult};

pub const WIDGET_LABEL: &str = "widget";
const META_WIDGET_CONFIG: &str = "desktop_widget_config";
const EDGE_MARGIN: f64 = 24.0;
const POS_SAVE_THROTTLE_MS: i64 = 350;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum WidgetSize {
    Sm,
    #[default]
    Md,
    Lg,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum WidgetPopoverStyle {
    #[default]
    Cloud,
    Hangtag,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PopoverSide {
    #[default]
    Left,
    Right,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct WidgetConfig {
    pub enabled: bool,
    pub size: WidgetSize,
    pub popover_style: WidgetPopoverStyle,
    pub always_on_top: bool,
    pub x: Option<f64>,
    pub y: Option<f64>,
}

impl Default for WidgetConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            size: WidgetSize::Md,
            popover_style: WidgetPopoverStyle::Cloud,
            always_on_top: true,
            x: None,
            y: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct WidgetConfigPatch {
    pub enabled: Option<bool>,
    pub size: Option<WidgetSize>,
    pub popover_style: Option<WidgetPopoverStyle>,
    pub always_on_top: Option<bool>,
    pub x: Option<Option<f64>>,
    pub y: Option<Option<f64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WidgetStatePayload {
    pub config: WidgetConfig,
    pub popover_side: PopoverSide,
    pub window_width: f64,
    pub window_height: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HitRegion {
    Circle { cx: f64, cy: f64, r: f64 },
    Rect { x: f64, y: f64, w: f64, h: f64 },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WidgetTaskStatus {
    Running,
    Attention,
    Failed,
    Unread,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WidgetTaskItem {
    pub id: String,
    pub space_id: String,
    pub title: String,
    pub engine: String,
    pub status: WidgetTaskStatus,
    pub step: Option<String>,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub progress_done: Option<u32>,
    pub progress_total: Option<u32>,
    pub additions: Option<i64>,
    pub deletions: Option<i64>,
    pub files_changed: Option<u32>,
    pub exit_code: Option<i32>,
    pub is_bot: bool,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<RelayBrief>,
    /// 核验结论；普通任务为空
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WidgetSnapshot {
    pub theme: String,
    pub tasks: Vec<WidgetTaskItem>,
    pub updated_at: i64,
}

impl Default for WidgetSnapshot {
    fn default() -> Self {
        Self {
            theme: "system".to_string(),
            tasks: Vec::new(),
            updated_at: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct WidgetOpenPayload {
    pub task_id: Option<String>,
    pub action: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WidgetReadyPayload {
    pub state: WidgetStatePayload,
    pub snapshot: WidgetSnapshot,
}

pub struct WidgetRuntime {
    config: Mutex<WidgetConfig>,
    popover_side: Mutex<PopoverSide>,
    hit_regions: Mutex<Vec<HitRegion>>,
    interactive_lock: AtomicBool,
    snapshot: Mutex<Option<WidgetSnapshot>>,
    hit_loop_gen: AtomicU64,
    last_ignore_cursor: AtomicBool,
    last_pos_save_ms: AtomicI64,
    tray_item: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
    menu_item: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
}

impl WidgetRuntime {
    pub fn new() -> Self {
        let cfg = WidgetConfig::default();
        let side = PopoverSide::Left;
        Self {
            hit_regions: Mutex::new(default_hit_regions(cfg.size, side)),
            config: Mutex::new(cfg),
            popover_side: Mutex::new(side),
            interactive_lock: AtomicBool::new(false),
            snapshot: Mutex::new(None),
            hit_loop_gen: AtomicU64::new(0),
            last_ignore_cursor: AtomicBool::new(true),
            last_pos_save_ms: AtomicI64::new(0),
            tray_item: Mutex::new(None),
            menu_item: Mutex::new(None),
        }
    }

    pub fn bind_tray_item(&self, item: CheckMenuItem<tauri::Wry>) {
        let enabled = self.config.lock().unwrap_or_else(|e| e.into_inner()).enabled;
        let _ = item.set_checked(enabled);
        *self.tray_item.lock().unwrap_or_else(|e| e.into_inner()) = Some(item);
    }

    #[cfg(target_os = "macos")]
    pub fn bind_menu_item(&self, item: CheckMenuItem<tauri::Wry>) {
        let enabled = self.config.lock().unwrap_or_else(|e| e.into_inner()).enabled;
        let _ = item.set_checked(enabled);
        *self.menu_item.lock().unwrap_or_else(|e| e.into_inner()) = Some(item);
    }

    fn sync_menu_checks(&self, enabled: bool) {
        if let Some(it) = self.tray_item.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = it.set_checked(enabled);
        }
        if let Some(it) = self.menu_item.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = it.set_checked(enabled);
        }
    }
}

/// 按小组件尺寸档位返回固定逻辑窗口尺寸（宽度包含猫与抛球区 + 异侧云泡/吊牌区，避免悬停时缩放窗口造成闪烁）。
pub fn window_logical_size(size: WidgetSize) -> (f64, f64) {
    match size {
        WidgetSize::Sm => (454.0, 164.0),
        WidgetSize::Md => (498.0, 192.0),
        WidgetSize::Lg => (556.0, 228.0),
    }
}

/// 小组件主体猫身与抛球区的大致宽度（用于初始命中区与左右翻转锚定）。
pub fn cat_stage_width(size: WidgetSize) -> f64 {
    match size {
        WidgetSize::Sm => 152.0,
        WidgetSize::Md => 192.0,
        WidgetSize::Lg => 248.0,
    }
}

/// 前端尚未上报精细命中区前的默认兜底命中区（仅覆盖猫身及尾尖抛球区，云泡预留侧保持完全穿透）。
pub fn default_hit_regions(size: WidgetSize, side: PopoverSide) -> Vec<HitRegion> {
    let (w, h) = window_logical_size(size);
    let stage_w = cat_stage_width(size);
    let cx = match side {
        PopoverSide::Left => w - stage_w * 0.52,
        PopoverSide::Right => stage_w * 0.52,
    };
    vec![HitRegion::Circle {
        cx,
        cy: h * 0.58,
        r: stage_w * 0.46,
    }]
}

/// 判定逻辑坐标点 `(x, y)` 是否落在任一交互命中区内（纯几何计算，零分配）。
pub fn point_in_hit_regions(x: f64, y: f64, regions: &[HitRegion]) -> bool {
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    regions.iter().any(|r| match *r {
        HitRegion::Circle { cx, cy, r } => {
            if r <= 0.0 {
                return false;
            }
            let dx = x - cx;
            let dy = y - cy;
            dx * dx + dy * dy <= r * r
        }
        HitRegion::Rect {
            x: rx,
            y: ry,
            w: rw,
            h: rh,
        } => rw > 0.0 && rh > 0.0 && x >= rx && x <= rx + rw && y >= ry && y <= ry + rh,
    })
}

/// 将小组件窗口钳位在显示器工作区内，避免拔掉外接屏后漂出屏幕。
pub fn clamp_window_position(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    work_x: f64,
    work_y: f64,
    work_w: f64,
    work_h: f64,
) -> (f64, f64) {
    let min_x = work_x;
    let max_x = (work_x + work_w - w).max(min_x);
    let min_y = work_y;
    let max_y = (work_y + work_h - h).max(min_y);
    (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
}

/// 根据窗口中心相对工作区中心的位置决定悬停云泡/吊牌朝左还是朝右展开。
pub fn resolve_popover_side(win_x: f64, win_w: f64, work_x: f64, work_w: f64) -> PopoverSide {
    let center = win_x + win_w * 0.5;
    let mid = work_x + work_w * 0.5;
    if center < mid {
        PopoverSide::Right
    } else {
        PopoverSide::Left
    }
}

pub fn load_config(store: &Store) -> WidgetConfig {
    let raw = store.meta_get(META_WIDGET_CONFIG).ok().flatten();
    match raw.as_deref() {
        Some(text) => serde_json::from_str::<WidgetConfig>(text).unwrap_or_default(),
        None => WidgetConfig::default(),
    }
}

pub fn save_config_to_store(store: &mut Store, cfg: &WidgetConfig) -> Result<(), String> {
    let json = serde_json::to_string(cfg).map_err(|e| format!("序列化小组件配置失败：{e}"))?;
    store
        .meta_set(META_WIDGET_CONFIG, Some(&json))
        .map_err(|e| format!("保存小组件配置失败：{e}"))
}

/// 在主窗口尚未就绪或隐藏驻留托盘时，直接从 SQLite 组装实时兜底快照。
pub fn build_fallback_snapshot(store: &Store, prev_theme: Option<&str>) -> WidgetSnapshot {
    let tasks = store.list_tasks().unwrap_or_default();
    let briefs: std::collections::HashMap<String, devpulse_core::model::TaskBrief> = store
        .task_briefs()
        .unwrap_or_default()
        .into_iter()
        .map(|b| (b.task_id.clone(), b))
        .collect();
    let mut items = Vec::new();
    for t in tasks {
        if t.archived_at.is_some() {
            continue;
        }
        let brief = briefs.get(&t.id);
        let turn_status = brief.and_then(|b| b.turn_status.as_deref());
        let engine = brief
            .map(|b| b.engine.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "codex".to_string());
        let is_bot = engine.starts_with("bot:");
        let relay = brief.and_then(|b| b.relay.clone());
        let checked = brief.and_then(|b| b.acceptance.clone()).filter(|a| a.state != AcceptanceState::Running);
        let relay_is = |status: &str| relay.as_ref().is_some_and(|r| r.status == status);
        let status = if relay.as_ref().is_some_and(|r| {
            r.status == "awaiting" && r.legs.get(r.current as usize - 1).is_some_and(|l| l.status == "interrupted")
        }) {
            Some(WidgetTaskStatus::Failed)
        } else if matches!(turn_status, Some("waiting_input"))
            || brief.map(|b| b.awaiting_confirmation).unwrap_or(false)
            || t.status == TaskStatus::Attention
        {
            Some(WidgetTaskStatus::Attention)
        } else if relay_is("running") || checked.as_ref().is_some_and(|a| a.state == AcceptanceState::Verifying) {
            // 两棒交接的间隙里上一回合已结束，但接力仍在跑
            Some(WidgetTaskStatus::Running)
        } else if matches!(turn_status, Some("failed")) {
            Some(WidgetTaskStatus::Failed)
        } else if t.status == TaskStatus::Active
            && matches!(turn_status, None | Some("running" | "queued"))
        {
            Some(WidgetTaskStatus::Running)
        } else {
            None
        };
        let Some(status) = status else {
            continue;
        };
        let step = if status == WidgetTaskStatus::Failed {
            brief.and_then(|b| b.failure_message.clone())
        } else {
            checked.as_ref().map(|a| a.headline.clone())
        };
        items.push(WidgetTaskItem {
            id: t.id,
            space_id: t.space_id,
            title: t.title,
            engine,
            status,
            step,
            started_at: brief.and_then(|b| b.started_at),
            ended_at: brief.and_then(|b| b.ended_at),
            progress_done: None,
            progress_total: None,
            additions: brief.and_then(|b| b.additions),
            deletions: brief.and_then(|b| b.deletions),
            files_changed: None,
            exit_code: None,
            is_bot,
            updated_at: t.last_activity_at.max(t.updated_at),
            relay,
            acceptance: checked.map(|a| a.headline),
        });
    }
    items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    WidgetSnapshot {
        theme: prev_theme.unwrap_or("system").to_string(),
        tasks: items,
        updated_at: now_ms(),
    }
}

fn current_state_payload(rt: &WidgetRuntime) -> WidgetStatePayload {
    let config = rt.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let popover_side = *rt.popover_side.lock().unwrap_or_else(|e| e.into_inner());
    let (window_width, window_height) = window_logical_size(config.size);
    WidgetStatePayload {
        config,
        popover_side,
        window_width,
        window_height,
    }
}

fn resolve_work_area(app: &AppHandle, target_x: Option<f64>, target_y: Option<f64>) -> (f64, f64, f64, f64) {
    let monitors = app.available_monitors().unwrap_or_default();
    if let (Some(tx), Some(ty)) = (target_x, target_y) {
        for m in &monitors {
            let scale = m.scale_factor().max(0.5);
            let wa = m.work_area();
            let wx = wa.position.x as f64 / scale;
            let wy = wa.position.y as f64 / scale;
            let ww = wa.size.width as f64 / scale;
            let wh = wa.size.height as f64 / scale;
            if tx >= wx - 80.0 && tx <= wx + ww + 80.0 && ty >= wy - 80.0 && ty <= wy + wh + 80.0 {
                return (wx, wy, ww, wh);
            }
        }
    }
    if let Ok(Some(m)) = app.primary_monitor() {
        let scale = m.scale_factor().max(0.5);
        let wa = m.work_area();
        return (
            wa.position.x as f64 / scale,
            wa.position.y as f64 / scale,
            wa.size.width as f64 / scale,
            wa.size.height as f64 / scale,
        );
    }
    if let Some(m) = monitors.first() {
        let scale = m.scale_factor().max(0.5);
        let wa = m.work_area();
        return (
            wa.position.x as f64 / scale,
            wa.position.y as f64 / scale,
            wa.size.width as f64 / scale,
            wa.size.height as f64 / scale,
        );
    }
    (0.0, 0.0, 1440.0, 900.0)
}

fn compute_window_placement(app: &AppHandle, cfg: &WidgetConfig) -> (f64, f64, f64, f64, PopoverSide) {
    let (w, h) = window_logical_size(cfg.size);
    let (wx, wy, ww, wh) = resolve_work_area(app, cfg.x, cfg.y);
    let raw_x = cfg.x.unwrap_or_else(|| wx + ww - w - EDGE_MARGIN);
    let raw_y = cfg.y.unwrap_or_else(|| wy + wh - h - EDGE_MARGIN);
    let (cx, cy) = clamp_window_position(raw_x, raw_y, w, h, wx, wy, ww, wh);
    let side = resolve_popover_side(cx, w, wx, ww);
    (cx, cy, w, h, side)
}

fn stop_hit_test_loop(rt: &WidgetRuntime) {
    rt.hit_loop_gen.fetch_add(1, Ordering::SeqCst);
    rt.interactive_lock.store(false, Ordering::SeqCst);
    rt.last_ignore_cursor.store(true, Ordering::SeqCst);
}

fn spawn_hit_test_loop(app: AppHandle, generation: u64) {
    tauri::async_runtime::spawn(async move {
        loop {
            let Some(rt) = app.try_state::<WidgetRuntime>() else {
                break;
            };
            if rt.hit_loop_gen.load(Ordering::Relaxed) != generation {
                break;
            }
            let Some(win) = app.get_webview_window(WIDGET_LABEL) else {
                break;
            };
            if !win.is_visible().unwrap_or(false) {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            if rt.interactive_lock.load(Ordering::Relaxed) {
                if rt.last_ignore_cursor.swap(false, Ordering::Relaxed) {
                    let _ = win.set_ignore_cursor_events(false);
                }
                tokio::time::sleep(Duration::from_millis(60)).await;
                continue;
            }
            let inside_outer = match (
                win.cursor_position(),
                win.outer_position(),
                win.outer_size(),
                win.scale_factor(),
            ) {
                (Ok(cursor), Ok(pos), Ok(size), Ok(scale)) => {
                    let scale = scale.max(0.5);
                    let lx = (cursor.x - pos.x as f64) / scale;
                    let ly = (cursor.y - pos.y as f64) / scale;
                    let lw = size.width as f64 / scale;
                    let lh = size.height as f64 / scale;
                    let in_box = lx >= -4.0 && lx <= lw + 4.0 && ly >= -4.0 && ly <= lh + 4.0;
                    let want_ignore = if in_box {
                        let regions = rt.hit_regions.lock().unwrap_or_else(|e| e.into_inner());
                        !point_in_hit_regions(lx, ly, &regions)
                    } else {
                        true
                    };
                    if rt.last_ignore_cursor.swap(want_ignore, Ordering::Relaxed) != want_ignore {
                        let _ = win.set_ignore_cursor_events(want_ignore);
                    }
                    in_box
                }
                _ => false,
            };
            let sleep_ms = if inside_outer { 30 } else { 140 };
            tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
        }
    });
}

fn emit_state_changed(app: &AppHandle, payload: &WidgetStatePayload) {
    let _ = app.emit("dp-widget-config", payload);
}

/// 初始化桌面小组件状态；仅在已完成首次向导且用户启用小组件时自动创建透明浮窗。
pub fn init_on_startup(app: &AppHandle, store: &Store, onboarding_done: bool) {
    let cfg = load_config(store);
    if let Some(rt) = app.try_state::<WidgetRuntime>() {
        *rt.config.lock().unwrap_or_else(|e| e.into_inner()) = cfg.clone();
        rt.sync_menu_checks(cfg.enabled);
    }
    if cfg.enabled && onboarding_done {
        sync_widget_window(app, true);
    }
}

/// 按当前配置创建/更新或销毁小组件窗口；关闭时彻底销毁 WebView 与轮询任务，零常驻开销。
pub fn sync_widget_window(app: &AppHandle, allow_show: bool) {
    let Some(rt) = app.try_state::<WidgetRuntime>() else {
        return;
    };
    let cfg = rt.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
    rt.sync_menu_checks(cfg.enabled);

    if !cfg.enabled || !allow_show {
        stop_hit_test_loop(&rt);
        if let Some(win) = app.get_webview_window(WIDGET_LABEL) {
            let _ = win.destroy();
        }
        emit_state_changed(app, &current_state_payload(&rt));
        return;
    }

    let (x, y, w, h, side) = compute_window_placement(app, &cfg);
    *rt.popover_side.lock().unwrap_or_else(|e| e.into_inner()) = side;

    if let Some(win) = app.get_webview_window(WIDGET_LABEL) {
        let _ = win.set_always_on_top(cfg.always_on_top);
        let _ = win.set_size(LogicalSize::new(w, h));
        let _ = win.set_position(LogicalPosition::new(x, y));
        let _ = win.show();
        emit_state_changed(app, &current_state_payload(&rt));
        return;
    }

    *rt.hit_regions.lock().unwrap_or_else(|e| e.into_inner()) = default_hit_regions(cfg.size, side);
    let builder = WebviewWindowBuilder::new(app, WIDGET_LABEL, WebviewUrl::App("index.html?window=widget".into()))
        .title("Miaomo 小组件")
        .inner_size(w, h)
        .position(x, y)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .resizable(false)
        .skip_taskbar(true)
        .always_on_top(cfg.always_on_top)
        .focused(false)
        .visible(false)
        .background_color(Color(0, 0, 0, 0));

    #[cfg(target_os = "macos")]
    let builder = builder.visible_on_all_workspaces(true).accept_first_mouse(true);

    match builder.build() {
        Ok(win) => {
            rt.last_ignore_cursor.store(true, Ordering::SeqCst);
            let _ = win.set_ignore_cursor_events(true);
            let generation = rt.hit_loop_gen.fetch_add(1, Ordering::SeqCst) + 1;
            spawn_hit_test_loop(app.clone(), generation);

            // 兜底显示：即便 WebView 冷启动略慢，也在 600ms 后确保可见（正常由 widget_ready 提前显示）
            let app_show = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(600)).await;
                if let Some(w) = app_show.get_webview_window(WIDGET_LABEL)
                    && !w.is_visible().unwrap_or(true)
                {
                    let _ = w.show();
                }
            });
            emit_state_changed(app, &current_state_payload(&rt));
        }
        Err(e) => {
            devpulse_runner::oplog::warn("widget", &format!("创建桌面小组件窗口失败：{e}"));
        }
    }
}

pub fn shutdown_widget(app: &AppHandle) {
    if let Some(rt) = app.try_state::<WidgetRuntime>() {
        stop_hit_test_loop(&rt);
    }
    if let Some(win) = app.get_webview_window(WIDGET_LABEL) {
        let _ = win.destroy();
    }
}

pub fn handle_window_moved(app: &AppHandle, pos: PhysicalPosition<i32>) {
    let Some(win) = app.get_webview_window(WIDGET_LABEL) else {
        return;
    };
    let Some(rt) = app.try_state::<WidgetRuntime>() else {
        return;
    };
    let scale = win.scale_factor().unwrap_or(1.0).max(0.5);
    let lx = pos.x as f64 / scale;
    let ly = pos.y as f64 / scale;
    let (w, h) = {
        let cfg = rt.config.lock().unwrap_or_else(|e| e.into_inner());
        window_logical_size(cfg.size)
    };
    let (wx, _wy, ww, _wh) = resolve_work_area(app, Some(lx), Some(ly));
    let next_side = resolve_popover_side(lx, w, wx, ww);
    let side_changed = {
        let mut guard = rt.popover_side.lock().unwrap_or_else(|e| e.into_inner());
        if *guard != next_side {
            *guard = next_side;
            true
        } else {
            false
        }
    };
    let cfg_snapshot = {
        let mut cfg = rt.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.x = Some(lx.round());
        cfg.y = Some(ly.round());
        cfg.clone()
    };
    let _ = h;
    let now = now_ms();
    let prev = rt.last_pos_save_ms.load(Ordering::Relaxed);
    if now - prev >= POS_SAVE_THROTTLE_MS {
        rt.last_pos_save_ms.store(now, Ordering::Relaxed);
        if let Some(st) = app.try_state::<AppState>() {
            let mut store = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
            let _ = save_config_to_store(&mut store, &cfg_snapshot);
        }
    }
    if side_changed {
        emit_state_changed(app, &current_state_payload(&rt));
    }
}

/// 当主窗口隐藏在托盘时，直接监听引擎关键状态变迁并刷新兜底快照推送至小组件，保证待审批/失败/完成提醒及时不漏。
pub fn on_engine_event_fallback(app: &AppHandle, ev: &EngineEvent) {
    let Some(win) = app.get_webview_window(WIDGET_LABEL) else {
        return;
    };
    let main_visible = app
        .get_webview_window("main")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false);
    if main_visible {
        return;
    }
    let relevant = match ev {
        EngineEvent::TaskUpdated { .. }
        | EngineEvent::TaskRemoved { .. }
        | EngineEvent::TurnUpdated { .. }
        | EngineEvent::Notify { .. } => true,
        EngineEvent::ItemAppended { item, .. } => item.kind == ItemKind::ApprovalRequest,
        _ => false,
    };
    if !relevant {
        return;
    }
    let (Some(st), Some(rt)) = (app.try_state::<AppState>(), app.try_state::<WidgetRuntime>()) else {
        return;
    };
    let prev_theme = rt
        .snapshot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|s| s.theme.clone());
    let snap = {
        let store = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
        build_fallback_snapshot(&store, prev_theme.as_deref())
    };
    *rt.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = Some(snap.clone());
    let _ = win.emit("dp-widget-snapshot", snap);
}

pub fn toggle_enabled_from_menu(app: &AppHandle) {
    let Some(rt) = app.try_state::<WidgetRuntime>() else {
        return;
    };
    let next_enabled = !rt.config.lock().unwrap_or_else(|e| e.into_inner()).enabled;
    let _ = apply_config_patch(
        app,
        WidgetConfigPatch {
            enabled: Some(next_enabled),
            ..Default::default()
        },
    );
}

fn apply_config_patch(app: &AppHandle, patch: WidgetConfigPatch) -> CmdResult<WidgetStatePayload> {
    let rt = app
        .try_state::<WidgetRuntime>()
        .ok_or_else(|| "桌面小组件服务未初始化".to_string())?;
    let next_cfg = {
        let mut cfg = rt.config.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = patch.enabled {
            cfg.enabled = v;
        }
        if let Some(v) = patch.size {
            cfg.size = v;
        }
        if let Some(v) = patch.popover_style {
            cfg.popover_style = v;
        }
        if let Some(v) = patch.always_on_top {
            cfg.always_on_top = v;
        }
        if let Some(v) = patch.x {
            cfg.x = v;
        }
        if let Some(v) = patch.y {
            cfg.y = v;
        }
        cfg.clone()
    };
    if let Some(st) = app.try_state::<AppState>() {
        let mut store = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
        save_config_to_store(&mut store, &next_cfg)?;
    }
    sync_widget_window(app, true);
    Ok(current_state_payload(&rt))
}

/// 处理小组件右键原生菜单与顶部菜单栏的点击事件；若被消费返回 `true`。
pub fn handle_menu_event(app: &AppHandle, id: &str) -> bool {
    if let Some(rt) = app.try_state::<WidgetRuntime>() {
        rt.interactive_lock.store(false, Ordering::SeqCst);
    }
    match id {
        "app_toggle_widget" | "tray_widget" => {
            toggle_enabled_from_menu(app);
            true
        }
        "widget_ctx_open_main" => {
            crate::show_main_window(app);
            true
        }
        "widget_ctx_new_task" => {
            crate::show_main_window(app);
            let _ = app.emit(
                "dp-widget-open-task",
                WidgetOpenPayload {
                    task_id: None,
                    action: Some("new_task".to_string()),
                },
            );
            true
        }
        "widget_ctx_style_cloud" => {
            let _ = apply_config_patch(
                app,
                WidgetConfigPatch {
                    popover_style: Some(WidgetPopoverStyle::Cloud),
                    ..Default::default()
                },
            );
            true
        }
        "widget_ctx_style_hangtag" => {
            let _ = apply_config_patch(
                app,
                WidgetConfigPatch {
                    popover_style: Some(WidgetPopoverStyle::Hangtag),
                    ..Default::default()
                },
            );
            true
        }
        "widget_ctx_size_sm" => {
            let _ = apply_config_patch(
                app,
                WidgetConfigPatch {
                    size: Some(WidgetSize::Sm),
                    ..Default::default()
                },
            );
            true
        }
        "widget_ctx_size_md" => {
            let _ = apply_config_patch(
                app,
                WidgetConfigPatch {
                    size: Some(WidgetSize::Md),
                    ..Default::default()
                },
            );
            true
        }
        "widget_ctx_size_lg" => {
            let _ = apply_config_patch(
                app,
                WidgetConfigPatch {
                    size: Some(WidgetSize::Lg),
                    ..Default::default()
                },
            );
            true
        }
        "widget_ctx_always_on_top" => {
            if let Some(rt) = app.try_state::<WidgetRuntime>() {
                let next = !rt.config.lock().unwrap_or_else(|e| e.into_inner()).always_on_top;
                let _ = apply_config_patch(
                    app,
                    WidgetConfigPatch {
                        always_on_top: Some(next),
                        ..Default::default()
                    },
                );
            }
            true
        }
        "widget_ctx_reset_pos" => {
            let _ = apply_config_patch(
                app,
                WidgetConfigPatch {
                    x: Some(None),
                    y: Some(None),
                    ..Default::default()
                },
            );
            true
        }
        "widget_ctx_hide" => {
            let _ = apply_config_patch(
                app,
                WidgetConfigPatch {
                    enabled: Some(false),
                    ..Default::default()
                },
            );
            true
        }
        _ => false,
    }
}

/// 读取 Windows 系统任务栏深浅主题（1 = 浅色任务栏，0 = 深色任务栏），用于选择匹配的托盘蜷猫图标。
#[cfg(windows)]
pub fn windows_taskbar_uses_light_theme() -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let subkey: Vec<u16> = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0"
        .encode_utf16()
        .collect();
    let value_name: Vec<u16> = "SystemUsesLightTheme\0".encode_utf16().collect();
    let mut data: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value_name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    status == 0 && data == 1
}

// ---------------------------------------------------------------- Tauri Commands

#[tauri::command]
pub fn widget_get_state(rt: State<'_, WidgetRuntime>) -> WidgetStatePayload {
    current_state_payload(&rt)
}

#[tauri::command]
pub fn widget_save_config(app: AppHandle, patch: WidgetConfigPatch) -> CmdResult<WidgetStatePayload> {
    apply_config_patch(&app, patch)
}

#[tauri::command]
pub fn widget_reset_position(app: AppHandle) -> CmdResult<WidgetStatePayload> {
    apply_config_patch(
        &app,
        WidgetConfigPatch {
            x: Some(None),
            y: Some(None),
            ..Default::default()
        },
    )
}

#[tauri::command]
pub fn widget_ready(app: AppHandle, st: State<'_, AppState>, rt: State<'_, WidgetRuntime>) -> WidgetReadyPayload {
    if let Some(win) = app.get_webview_window(WIDGET_LABEL) {
        let _ = win.show();
    }
    let snapshot = rt
        .snapshot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(|| {
            let store = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
            build_fallback_snapshot(&store, None)
        });
    WidgetReadyPayload {
        state: current_state_payload(&rt),
        snapshot,
    }
}

#[tauri::command]
pub fn widget_get_snapshot(st: State<'_, AppState>, rt: State<'_, WidgetRuntime>) -> WidgetSnapshot {
    if let Some(cached) = rt.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return cached;
    }
    let store = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
    build_fallback_snapshot(&store, None)
}

#[tauri::command]
pub fn widget_publish_snapshot(app: AppHandle, rt: State<'_, WidgetRuntime>, snapshot: WidgetSnapshot) {
    *rt.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = Some(snapshot.clone());
    if let Some(win) = app.get_webview_window(WIDGET_LABEL) {
        let _ = win.emit("dp-widget-snapshot", snapshot);
    }
}

#[tauri::command]
pub fn widget_set_hit_regions(
    app: AppHandle,
    rt: State<'_, WidgetRuntime>,
    regions: Vec<HitRegion>,
    interactive_lock: bool,
) {
    if !regions.is_empty() {
        *rt.hit_regions.lock().unwrap_or_else(|e| e.into_inner()) = regions;
    }
    rt.interactive_lock.store(interactive_lock, Ordering::SeqCst);
    if interactive_lock
        && let Some(win) = app.get_webview_window(WIDGET_LABEL)
        && rt.last_ignore_cursor.swap(false, Ordering::SeqCst)
    {
        let _ = win.set_ignore_cursor_events(false);
    }
}

#[tauri::command]
pub fn widget_open_task(app: AppHandle, task_id: Option<String>, action: Option<String>) {
    crate::show_main_window(&app);
    let _ = app.emit("dp-widget-open-task", WidgetOpenPayload { task_id, action });
}

#[tauri::command]
pub fn widget_onboarding_completed(app: AppHandle) {
    sync_widget_window(&app, true);
}

#[tauri::command]
pub fn widget_show_context_menu(app: AppHandle, rt: State<'_, WidgetRuntime>) -> CmdResult<()> {
    let Some(win) = app.get_webview_window(WIDGET_LABEL) else {
        return Ok(());
    };
    let cfg = rt.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
    rt.interactive_lock.store(true, Ordering::SeqCst);
    if rt.last_ignore_cursor.swap(false, Ordering::SeqCst) {
        let _ = win.set_ignore_cursor_events(false);
    }

    let open_main = MenuItem::with_id(&app, "widget_ctx_open_main", "打开 Miaomo 主窗口", true, None::<&str>)
        .map_err(|e| e.to_string())?;
    let new_task = MenuItem::with_id(&app, "widget_ctx_new_task", "新建任务", true, None::<&str>)
        .map_err(|e| e.to_string())?;
    let sep1 = PredefinedMenuItem::separator(&app).map_err(|e| e.to_string())?;

    let style_cloud = CheckMenuItem::with_id(
        &app,
        "widget_ctx_style_cloud",
        "浮云（默认）",
        true,
        cfg.popover_style == WidgetPopoverStyle::Cloud,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    let style_hangtag = CheckMenuItem::with_id(
        &app,
        "widget_ctx_style_hangtag",
        "吊牌",
        true,
        cfg.popover_style == WidgetPopoverStyle::Hangtag,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    let style_sub = Submenu::with_items(&app, "悬停浮窗形态", true, &[&style_cloud, &style_hangtag])
        .map_err(|e| e.to_string())?;

    let size_sm = CheckMenuItem::with_id(
        &app,
        "widget_ctx_size_sm",
        "小（轻巧）",
        true,
        cfg.size == WidgetSize::Sm,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    let size_md = CheckMenuItem::with_id(
        &app,
        "widget_ctx_size_md",
        "中（默认）",
        true,
        cfg.size == WidgetSize::Md,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    let size_lg = CheckMenuItem::with_id(
        &app,
        "widget_ctx_size_lg",
        "大（醒目）",
        true,
        cfg.size == WidgetSize::Lg,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    let size_sub = Submenu::with_items(&app, "小组件尺寸", true, &[&size_sm, &size_md, &size_lg])
        .map_err(|e| e.to_string())?;

    let always_top = CheckMenuItem::with_id(
        &app,
        "widget_ctx_always_on_top",
        "始终置顶",
        true,
        cfg.always_on_top,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    let reset_pos = MenuItem::with_id(&app, "widget_ctx_reset_pos", "重置位置到右下角", true, None::<&str>)
        .map_err(|e| e.to_string())?;
    let sep2 = PredefinedMenuItem::separator(&app).map_err(|e| e.to_string())?;
    let hide = MenuItem::with_id(&app, "widget_ctx_hide", "隐藏桌面小组件", true, None::<&str>)
        .map_err(|e| e.to_string())?;

    let menu = Menu::with_items(
        &app,
        &[
            &open_main,
            &new_task,
            &sep1,
            &style_sub,
            &size_sub,
            &always_top,
            &reset_pos,
            &sep2,
            &hide,
        ],
    )
    .map_err(|e| e.to_string())?;

    let res = win.popup_menu(&menu).map_err(|e| e.to_string());
    // 菜单关闭后立刻释放交互锁，恢复空白区点击穿透
    rt.interactive_lock.store(false, Ordering::SeqCst);
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_core::model::{NewTask, TurnIntent, TurnStatus};

    #[test]
    fn config_roundtrip_and_defaults() {
        let mut store = Store::open_in_memory().unwrap();
        let def = load_config(&store);
        assert!(def.enabled);
        assert_eq!(def.size, WidgetSize::Md);
        assert_eq!(def.popover_style, WidgetPopoverStyle::Cloud);
        assert!(def.always_on_top);
        assert_eq!(def.x, None);

        let custom = WidgetConfig {
            enabled: false,
            size: WidgetSize::Lg,
            popover_style: WidgetPopoverStyle::Hangtag,
            always_on_top: false,
            x: Some(120.0),
            y: Some(340.0),
        };
        save_config_to_store(&mut store, &custom).unwrap();
        assert_eq!(load_config(&store), custom);
    }

    #[test]
    fn hit_regions_circle_rect_and_passthrough() {
        let regions = vec![
            HitRegion::Circle {
                cx: 420.0,
                cy: 120.0,
                r: 60.0,
            },
            HitRegion::Rect {
                x: 8.0,
                y: 16.0,
                w: 298.0,
                h: 110.0,
            },
        ];
        assert!(point_in_hit_regions(420.0, 120.0, &regions));
        assert!(point_in_hit_regions(479.0, 120.0, &regions));
        assert!(!point_in_hit_regions(482.0, 120.0, &regions));
        assert!(point_in_hit_regions(120.0, 60.0, &regions));
        // 空白角落穿透
        assert!(!point_in_hit_regions(120.0, 180.0, &regions));
        assert!(!point_in_hit_regions(f64::NAN, 10.0, &regions));
    }

    #[test]
    fn clamp_and_side_flip_across_monitors() {
        let (x, y) = clamp_window_position(2200.0, 1200.0, 498.0, 192.0, 0.0, 0.0, 1920.0, 1040.0);
        assert_eq!(x, 1920.0 - 498.0);
        assert_eq!(y, 1040.0 - 192.0);
        assert_eq!(resolve_popover_side(x, 498.0, 0.0, 1920.0), PopoverSide::Left);

        let (lx, ly) = clamp_window_position(-100.0, -20.0, 498.0, 192.0, 0.0, 0.0, 1920.0, 1040.0);
        assert_eq!((lx, ly), (0.0, 0.0));
        assert_eq!(resolve_popover_side(lx, 498.0, 0.0, 1920.0), PopoverSide::Right);
    }

    #[test]
    fn fallback_snapshot_classifies_tasks_and_skips_archived() {
        let mut store = Store::open_in_memory().unwrap();

        let mk_task = |store: &mut Store, title: &str, engine: &str| {
            store
                .create_task(&NewTask {
                    project_id: None,
                    space_id: None,
                    title: Some(title.into()),
                    scratch: true,
                    in_place: false,
                    base_ref: None,
                    engine: Some(engine.into()),
                    source: None,
                })
                .unwrap()
        };

        // 1. 进行中任务
        let d_run = mk_task(&mut store, "运行任务", "codex");
        store.start_turn(&d_run.sessions[0].id, TurnIntent::Start, "run").unwrap();

        // 2. 待审批任务
        let d_wait = mk_task(&mut store, "待批任务", "claude");
        store.start_turn(&d_wait.sessions[0].id, TurnIntent::Start, "wait").unwrap();
        store.set_task_status(&d_wait.task.id, TaskStatus::Attention).unwrap();

        // 3. 执行失败任务
        let d_fail = mk_task(&mut store, "失败任务", "opencode");
        let turn_fail = store.start_turn(&d_fail.sessions[0].id, TurnIntent::Start, "fail").unwrap();
        store
            .finish_turn(&turn_fail.id, TurnStatus::Failed, Some(("error", "exit code 1")))
            .unwrap();

        // 4. 已归档任务（不应出现在小组件）
        let d_arch = mk_task(&mut store, "归档任务", "gemini");
        store.start_turn(&d_arch.sessions[0].id, TurnIntent::Start, "arch").unwrap();
        store.set_task_archived(&d_arch.task.id, true).unwrap();

        let snap = build_fallback_snapshot(&store, Some("dark"));
        assert_eq!(snap.theme, "dark");
        assert_eq!(snap.tasks.len(), 3);
        let by_id: std::collections::HashMap<_, _> = snap.tasks.iter().map(|i| (i.id.as_str(), i)).collect();
        assert_eq!(by_id[d_run.task.id.as_str()].status, WidgetTaskStatus::Running);
        assert_eq!(by_id[d_wait.task.id.as_str()].status, WidgetTaskStatus::Attention);
        assert_eq!(by_id[d_fail.task.id.as_str()].status, WidgetTaskStatus::Failed);
        assert_eq!(by_id[d_fail.task.id.as_str()].step.as_deref(), Some("exit code 1"));
        assert!(!by_id.contains_key(d_arch.task.id.as_str()));
    }

    #[test]
    fn fallback_snapshot_follows_relay_between_legs_and_when_interrupted() {
        use devpulse_core::store::relay::{NewRelayLeg, RelayRole, RelaySpec};
        let mut store = Store::open_in_memory().unwrap();
        let d = store
            .create_task(&NewTask { title: Some("接力".into()), scratch: true, engine: Some("claude".into()), ..Default::default() })
            .unwrap();
        let turn = store.start_turn(&d.sessions[0].id, TurnIntent::Start, "plan").unwrap();
        store.finish_turn(&turn.id, TurnStatus::Completed, None).unwrap();
        store.set_task_status(&d.task.id, TaskStatus::Active).unwrap();
        let leg = |role, engine: &str| NewRelayLeg { role, engine: engine.into(), model: None, effort: None, instruction: String::new() };
        let mut c = store
            .create_relay(&d.task.id, &RelaySpec::default(), &[leg(RelayRole::Plan, "claude"), leg(RelayRole::Execute, "codex")], true)
            .unwrap();
        c.status = "running".into();
        store.save_relay(&c).unwrap();
        let first = |s: &Store| build_fallback_snapshot(s, None).tasks.remove(0);
        assert_eq!(first(&store).status, WidgetTaskStatus::Running, "两棒之间上一回合已结束，仍在接力");
        assert_eq!(first(&store).relay.unwrap().legs.len(), 2);

        c.status = "awaiting".into();
        store.save_relay(&c).unwrap();
        let mut l = c.legs[0].clone();
        l.status = "interrupted".into();
        store.save_relay_leg(&c.id, &l).unwrap();
        store.set_task_status(&d.task.id, TaskStatus::Attention).unwrap();
        assert_eq!(first(&store).status, WidgetTaskStatus::Failed);
    }

    #[test]
    fn icons_are_valid_miaomo_curled_cat_assets() {
        let app_svg = include_str!("../../app-icon.svg");
        assert!(app_svg.contains("Miaomo"), "app-icon.svg 应已更新为 Miaomo 新蜷猫图标");
        assert!(!app_svg.contains("#537bff"), "app-icon.svg 不应残留旧 DevPulse 蓝色方块");

        let tray_mac = include_bytes!("../icons/tray-template.png");
        assert!(tray_mac.starts_with(b"\x89PNG\r\n\x1a\n"));
        let tray_win_dark = include_bytes!("../icons/tray-win-dark.png");
        assert!(tray_win_dark.starts_with(b"\x89PNG\r\n\x1a\n"));
        let tray_win_light = include_bytes!("../icons/tray-win-light.png");
        assert!(tray_win_light.starts_with(b"\x89PNG\r\n\x1a\n"));
        let win_ico = include_bytes!("../icons/icon.ico");
        assert_eq!(&win_ico[0..4], &[0, 0, 1, 0], "icon.ico 必须是合法多尺寸 Windows ICO");
        let frame_count = u16::from_le_bytes([win_ico[4], win_ico[5]]);
        assert_eq!(frame_count, 7, "icon.ico 应包含 16/24/32/48/64/128/256 七档 DPI 尺寸帧，实际 {frame_count}");
        for i in 0..usize::from(frame_count) {
            let entry = 6 + i * 16;
            let w = if win_ico[entry] == 0 { 256 } else { usize::from(win_ico[entry]) };
            let planes = u16::from_le_bytes([win_ico[entry + 4], win_ico[entry + 5]]);
            let bpp = u16::from_le_bytes([win_ico[entry + 6], win_ico[entry + 7]]);
            let size = u32::from_le_bytes([
                win_ico[entry + 8],
                win_ico[entry + 9],
                win_ico[entry + 10],
                win_ico[entry + 11],
            ]) as usize;
            let offset = u32::from_le_bytes([
                win_ico[entry + 12],
                win_ico[entry + 13],
                win_ico[entry + 14],
                win_ico[entry + 15],
            ]) as usize;
            assert_eq!(planes, 1, "{w}px 帧 planes 必须为 1");
            assert_eq!(bpp, 32, "{w}px 帧必须为 32bpp");
            let frame = &win_ico[offset..offset + size];
            if w == 256 {
                assert!(frame.starts_with(b"\x89PNG\r\n\x1a\n"), "256px 帧应为 PNG");
            } else {
                let bih = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
                assert_eq!(bih, 40, "{w}px 帧应为标准 32-bit DIB（BITMAPINFOHEADER）");
            }
        }
        let hooks = include_str!("../windows/hooks.nsh");
        assert!(hooks.contains("NSIS_HOOK_POSTINSTALL") && hooks.contains("SHChangeNotify"));
    }
}
