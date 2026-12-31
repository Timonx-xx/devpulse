//! macOS 屏幕顶部菜单栏：替换 Tauri 默认英文菜单，补齐 ⌘ 系快捷键入口。
//!
//! 与页面内快捷键不会重复触发：WKWebView 先把按键交给页面，页面 `preventDefault` 后菜单不再响应；
//! 窗口隐藏或焦点不在页面时才由菜单兜底。Windows / Linux 不挂窗口菜单。

use std::sync::atomic::Ordering;

use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu, WINDOW_SUBMENU_ID};
use tauri::{Emitter, Manager};

/// 菜单项 ID、对应的前端动作（经 `dp-tray-action` 下发）。
const ACTIONS: &[(&str, &str)] = &[
    ("app_check_update", "check_update"),
    ("app_settings", "settings"),
    ("app_new_task", "new_task"),
    ("app_search", "search"),
    ("app_toggle_side", "toggle_side"),
    ("app_shortcuts", "shortcuts"),
    ("app_manual", "manual"),
    ("app_feedback", "feedback"),
];

const QUIT_ID: &str = "app_quit";

fn action_for(id: &str) -> Option<&'static str> {
    ACTIONS.iter().find(|(k, _)| *k == id).map(|(_, a)| *a)
}

pub fn install(app: &tauri::App) -> tauri::Result<()> {
    let h = app.handle();
    let item = |id: &str, text: &str, key: Option<&str>| MenuItem::with_id(h, id, text, true, key);
    let sep = || PredefinedMenuItem::separator(h);

    let app_menu = Submenu::with_items(
        h,
        "Miaomo",
        true,
        &[
            &PredefinedMenuItem::about(h, Some("关于 Miaomo"), None)?,
            &item("app_check_update", "检查更新…", None)?,
            &sep()?,
            &item("app_settings", "设置…", Some("Cmd+,"))?,
            &sep()?,
            &PredefinedMenuItem::services(h, Some("服务"))?,
            &sep()?,
            &PredefinedMenuItem::hide(h, Some("隐藏 Miaomo"))?,
            &PredefinedMenuItem::hide_others(h, Some("隐藏其他"))?,
            &PredefinedMenuItem::show_all(h, Some("全部显示"))?,
            &sep()?,
            // 与托盘「退出」走同一条路径，确保子进程与数据库正常收尾
            &item(QUIT_ID, "退出 Miaomo", Some("Cmd+Q"))?,
        ],
    )?;
    let file = Submenu::with_items(
        h,
        "文件",
        true,
        &[
            &item("app_new_task", "新建任务", Some("Cmd+N"))?,
            &sep()?,
            &PredefinedMenuItem::close_window(h, Some("关闭窗口"))?,
        ],
    )?;
    // 编辑菜单必须使用系统预置项，否则输入框内 ⌘C / ⌘V / ⌘Z 不生效
    let edit = Submenu::with_items(
        h,
        "编辑",
        true,
        &[
            &PredefinedMenuItem::undo(h, Some("撤销"))?,
            &PredefinedMenuItem::redo(h, Some("重做"))?,
            &sep()?,
            &PredefinedMenuItem::cut(h, Some("剪切"))?,
            &PredefinedMenuItem::copy(h, Some("拷贝"))?,
            &PredefinedMenuItem::paste(h, Some("粘贴"))?,
            &PredefinedMenuItem::select_all(h, Some("全选"))?,
        ],
    )?;
    let widget_toggle = CheckMenuItem::with_id(h, "app_toggle_widget", "显示桌面小组件", true, true, None::<&str>)?;
    if let Some(rt) = app.try_state::<crate::widget::WidgetRuntime>() {
        rt.bind_menu_item(widget_toggle.clone());
    }
    let view = Submenu::with_items(
        h,
        "显示",
        true,
        &[
            &item("app_search", "全局搜索", Some("Cmd+K"))?,
            &item("app_toggle_side", "显示或隐藏侧栏", Some("Cmd+B"))?,
            &widget_toggle,
            &sep()?,
            &PredefinedMenuItem::fullscreen(h, Some("进入或退出全屏"))?,
        ],
    )?;
    let window = Submenu::with_id_and_items(
        h,
        WINDOW_SUBMENU_ID,
        "窗口",
        true,
        &[
            &PredefinedMenuItem::minimize(h, Some("最小化"))?,
            &PredefinedMenuItem::maximize(h, Some("缩放"))?,
        ],
    )?;
    let help = Submenu::with_items(
        h,
        "帮助",
        true,
        &[
            &item("app_manual", "新手图文手册", None)?,
            &item("app_shortcuts", "快捷键清单", Some("Cmd+/"))?,
            &sep()?,
            &item("app_feedback", "反馈与诊断…", None)?,
        ],
    )?;
    app.set_menu(Menu::with_items(h, &[&app_menu, &file, &edit, &view, &window, &help])?)?;

    app.on_menu_event(|app, event| {
        let id = event.id().as_ref();
        if crate::widget::handle_menu_event(app, id) {
            return;
        }
        if id == QUIT_ID {
            if let Some(st) = app.try_state::<crate::AppState>() {
                st.allow_close.store(true, Ordering::SeqCst);
            }
            app.exit(0);
        } else if let Some(action) = action_for(id) {
            crate::show_main_window(app);
            let _ = app.emit("dp-tray-action", action);
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_actions_are_handled_by_frontend() {
        let app_tsx = include_str!("../../src/App.tsx");
        for (id, action) in ACTIONS {
            assert!(app_tsx.contains(&format!("case \"{action}\":")), "App.tsx 未处理菜单动作 {action}");
            assert_eq!(action_for(id), Some(*action));
        }
        assert_eq!(action_for("tray_new_task"), None);
        assert_eq!(action_for(QUIT_ID), None);
    }
}
