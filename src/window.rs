use std::{path::PathBuf, sync::Arc};

use tao::{
    dpi::LogicalSize,
    event::{Event, StartCause, WindowEvent},
    event_loop::{ControlFlow, EventLoop, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget},
    window::{Icon, Window, WindowBuilder},
};
use tray_icon::{
    MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem},
};
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder, cookie::Cookie};

const ICON: &[u8] = include_bytes!("../assets/icon.rgba");

pub enum Action {
    Show,
    Quit,
}

pub enum Page {
    /// Address of the server and the session of the window.
    App {
        port: u16,
        session: String,
    },
    Error(String),
}

pub fn event_loop() -> EventLoop<Action> {
    EventLoopBuilder::with_user_event().build()
}

pub type Proxy = EventLoopProxy<Action>;

pub fn run(event_loop: EventLoop<Action>, page: Page, data: PathBuf, hidden: bool) -> ! {
    let mut context = WebContext::new(Some(data));
    let mut open = None;
    let mut tray = None;
    let proxy = event_loop.create_proxy();
    event_loop.run(move |event, target, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => {
                match create_tray(&proxy) {
                    Ok(icon) => tray = Some(icon),
                    Err(e) => eprintln!("can't add the tray icon: {e}"),
                }
                if !hidden || tray.is_none() {
                    show(&mut open, target, &page, &mut context);
                }
            }
            Event::UserEvent(Action::Show) => show(&mut open, target, &page, &mut context),
            Event::UserEvent(Action::Quit) => *flow = ControlFlow::Exit,
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                open = None;
                if tray.is_none() {
                    *flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
    })
}

fn create_tray(proxy: &Proxy) -> Result<TrayIcon, Box<dyn std::error::Error>> {
    let menu = Menu::new();
    menu.append(&MenuItem::with_id("open", "Open Hafen", true, None))?;
    menu.append(&MenuItem::with_id("quit", "Quit", true, None))?;
    let events = proxy.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let _ = events.send_event(if event.id == "quit" {
            Action::Quit
        } else {
            Action::Show
        });
    })));
    let events = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |event| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            ..
        } = event
        {
            let _ = events.send_event(Action::Show);
        }
    }));
    let icon = tray_icon::Icon::from_rgba(ICON.into(), 32, 32)?;
    let tray = TrayIconBuilder::new()
        .with_tooltip("Hafen")
        .with_icon(icon)
        .with_menu(Box::new(menu));
    Ok(tray.with_menu_on_left_click(false).build()?)
}

fn show(
    open: &mut Option<(WebView, Window)>,
    target: &EventLoopWindowTarget<Action>,
    page: &Page,
    context: &mut WebContext,
) {
    if let Some((_, window)) = open {
        window.set_minimized(false);
        window.set_focus();
        return;
    }
    match create(target, page, context) {
        Ok(created) => *open = Some(created),
        Err(e) => eprintln!("can't open the window: {e}"),
    }
}

fn create(
    target: &EventLoopWindowTarget<Action>,
    page: &Page,
    context: &mut WebContext,
) -> Result<(WebView, Window), Box<dyn std::error::Error>> {
    let window = WindowBuilder::new()
        .with_title("Hafen")
        .with_window_icon(Some(Icon::from_rgba(ICON.into(), 32, 32)?))
        .with_inner_size(LogicalSize::new(1000, 680))
        .with_min_inner_size(LogicalSize::new(420, 400))
        .build(target)?;
    let builder =
        WebViewBuilder::new_with_web_context(context).with_new_window_req_handler(|url, _| {
            open_in_browser(&url);
            NewWindowResponse::Deny
        });
    let view = match page {
        Page::App { port, session } => {
            let view = builder.with_url("about:blank").build(&window)?;
            let cookie = Cookie::build(("hafen_session", session.as_str()))
                .domain("127.0.0.1")
                .path("/")
                .http_only(true)
                .same_site(wry::cookie::SameSite::Strict);
            view.set_cookie(&cookie.build())?;
            view.load_url(&format!("http://127.0.0.1:{port}/"))?;
            view
        }
        Page::Error(error) => {
            let error = error.replace('&', "&amp;").replace('<', "&lt;");
            let style = "color-scheme: light dark; font: 1rem/1.5 system-ui; margin: 2rem; white-space: pre-wrap";
            builder
                .with_html(format!(
                    "<body style='{style}'><h1>Hafen can't start</h1>{error}"
                ))
                .build(&window)?
        }
    };
    Ok((view, window))
}

fn open_in_browser(url: &str) {
    if url.starts_with("http://") || url.starts_with("https://") {
        let program = if cfg!(windows) {
            "explorer"
        } else {
            "xdg-open"
        };
        if let Err(e) = std::process::Command::new(program).arg(url).spawn() {
            eprintln!("can't open {url}: {e}");
        }
    }
}
