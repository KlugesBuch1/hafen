use std::path::PathBuf;

use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoop, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget},
    window::{Icon, Window, WindowBuilder},
};
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder, cookie::Cookie};

const ICON: &[u8] = include_bytes!("../assets/icon.rgba");

pub enum Action {
    Show,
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

pub fn run(event_loop: EventLoop<Action>, page: Page, data: PathBuf) -> ! {
    let mut context = WebContext::new(Some(data));
    let mut open = None;
    event_loop.run(move |event, target, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(tao::event::StartCause::Init) | Event::UserEvent(Action::Show) => {
                show(&mut open, target, &page, &mut context)
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => *flow = ControlFlow::Exit,
            _ => {}
        }
    })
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
