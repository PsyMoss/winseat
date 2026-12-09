//! The system-tray icon (Windows). Elsewhere `Tray::new()` is `None` and the panel behaves as before.

/// What the person asked for through the icon since the last poll.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    None,
    /// Left click on the icon, or the "Show / hide" menu item.
    #[cfg_attr(not(windows), allow(dead_code))]
    Toggle,
    #[cfg_attr(not(windows), allow(dead_code))]
    Quit,
}

#[cfg(windows)]
pub struct Tray {
    _icon: tray_icon::TrayIcon,
    toggle: tray_icon::menu::MenuId,
    quit: tray_icon::menu::MenuId,
}

#[cfg(windows)]
impl Tray {
    pub fn new() -> Option<Tray> {
        use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem};
        let toggle = MenuItem::new("Show / hide", true, None);
        let quit = MenuItem::new("Quit Winseat panel", true, None);
        let menu = Menu::new();
        menu.append_items(&[&toggle, &PredefinedMenuItem::separator(), &quit]).ok()?;
        // Resource 1 is the icon winresource embeds into the .exe (packaging/icon/winseat.ico).
        let icon = tray_icon::Icon::from_resource(1, None).ok()?;
        let built = tray_icon::TrayIconBuilder::new()
            .with_icon(icon)
            .with_tooltip("Winseat")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .map_err(|e| eprintln!("winseat-panel: no tray icon: {e}"))
            .ok()?;
        Some(Tray { _icon: built, toggle: toggle.id().clone(), quit: quit.id().clone() })
    }

    pub fn poll(&self) -> Action {
        use tray_icon::menu::MenuEvent;
        use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};
        let mut action = Action::None;
        while let Ok(e) = MenuEvent::receiver().try_recv() {
            if e.id == self.quit {
                return Action::Quit;
            }
            if e.id == self.toggle {
                action = Action::Toggle;
            }
        }
        while let Ok(e) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                action = Action::Toggle;
            }
        }
        action
    }
}

#[cfg(not(windows))]
pub struct Tray;

#[cfg(not(windows))]
impl Tray {
    pub fn new() -> Option<Tray> {
        None
    }

    pub fn poll(&self) -> Action {
        Action::None
    }
}
