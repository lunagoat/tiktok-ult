//! ttu-bridge: a (normally hidden) tiktok.com webview that the native client
//! drives over JSON lines on stdin/stdout.
//!
//! stdin  commands: {"cmd":"call","id":1,"path":"/api/..","params":{..},"method":"GET","body":..}
//!                  {"cmd":"pagedata","id":2,"path":"/@user"}  a page's embedded hydration JSON
//!                  {"cmd":"universal","id":2}   the loaded page's rehydration JSON
//!                  {"cmd":"cookies","id":3}     cookie header for media requests
//!                  {"cmd":"show"} {"cmd":"hide"} {"cmd":"navigate","url":".."}
//!                  {"cmd":"eval","js":".."} {"cmd":"quit"}
//! stdout events (each line prefixed with "@ttu "): whatever inject.js posts
//!                  (ready / template / captured / resp) plus
//!                  {"type":"cookies",..} {"type":"page",..} {"type":"window",..}

use std::io::{BufRead, Write};

use serde_json::{json, Value};
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    platform::unix::WindowExtUnix,
    window::WindowBuilder,
};
use gtk::prelude::*;
use wry::{PageLoadEvent, WebContext, WebViewBuilder, WebViewBuilderExtUnix, WebViewExtUnix};

const HOME: &str = "https://www.tiktok.com/foryou";
const UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36";

enum Ev {
    Cmd(Value),
    Ipc(String),
    Page(bool, String),
}

fn emit(v: &Value) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "@ttu {v}");
    let _ = o.flush();
}

fn main() {
    let start_visible = std::env::args().any(|a| a == "--show");
    // The webview is rendered offscreen most of the time; GL compositing is
    // neither available there nor needed.
    std::env::set_var("WEBKIT_DISABLE_COMPOSITING_MODE", "1");
    std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    let data_dir = dirs::data_dir()
        .unwrap_or_else(|| ".".into())
        .join("tiktok-ult")
        .join("webview");
    let _ = std::fs::create_dir_all(&data_dir);

    let event_loop = EventLoopBuilder::<Ev>::with_user_event().build();
    let window = WindowBuilder::new()
        .with_title("TikTok login — tiktok-ult")
        .with_inner_size(LogicalSize::new(480.0, 820.0))
        .with_visible(false)
        .build(&event_loop)
        .expect("window");

    // While "hidden" the webview lives in an offscreen GTK window, so the page
    // still sees a visible, normally sized viewport (TikTok's feed and request
    // signing misbehave in a zero-size hidden document).
    let offscreen = gtk::OffscreenWindow::new();
    offscreen.set_default_size(1280, 900);

    let mut ctx = WebContext::new(Some(data_dir));
    let p_ipc = event_loop.create_proxy();
    let p_page = event_loop.create_proxy();
    let webview = WebViewBuilder::new_with_web_context(&mut ctx)
        .with_url(HOME)
        .with_user_agent(UA)
        .with_autoplay(false)
        .with_devtools(std::env::var_os("TTU_DEVTOOLS").is_some())
        .with_initialization_script(include_str!("inject.js"))
        .with_ipc_handler(move |req| {
            let _ = p_ipc.send_event(Ev::Ipc(req.into_body()));
        })
        .with_on_page_load_handler(move |ev, url| {
            let _ = p_page.send_event(Ev::Page(matches!(ev, PageLoadEvent::Finished), url));
        })
        .build_gtk(&offscreen)
        .expect("webview");
    offscreen.show_all();

    let set_shown = {
        let vbox = window.default_vbox().expect("vbox").clone();
        let offscreen = offscreen.clone();
        move |webview: &wry::WebView, window: &tao::window::Window, shown: bool| {
            if shown {
                let _ = webview.reparent(&vbox);
                vbox.show_all();
                window.set_visible(true);
                window.set_focus();
            } else {
                window.set_visible(false);
                let _ = webview.reparent(&offscreen);
                offscreen.show_all();
            }
            emit(&json!({"type": "window", "visible": shown}));
        }
    };
    let mut pending_show = start_visible;

    let p_cmd = event_loop.create_proxy();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            match serde_json::from_str::<Value>(&line) {
                Ok(v) => {
                    if p_cmd.send_event(Ev::Cmd(v)).is_err() {
                        break;
                    }
                }
                Err(e) => eprintln!("ttu-bridge: bad command: {e}"),
            }
        }
        // Parent went away.
        let _ = p_cmd.send_event(Ev::Cmd(json!({"cmd": "quit"})));
    });

    let cookie_header = |webview: &wry::WebView| -> (String, bool) {
        let cookies = webview
            .cookies_for_url("https://www.tiktok.com/")
            .unwrap_or_default();
        let logged_in = cookies
            .iter()
            .any(|c| c.name() == "sessionid" && !c.value().is_empty());
        let header = cookies
            .iter()
            .map(|c| format!("{}={}", c.name(), c.value()))
            .collect::<Vec<_>>()
            .join("; ");
        (header, logged_in)
    };

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => set_shown(&webview, &window, false),
            Event::NewEvents(_) if pending_show => {
                pending_show = false;
                set_shown(&webview, &window, true);
            }
            Event::UserEvent(Ev::Ipc(body)) => {
                // Already JSON; pass through untouched.
                let mut o = std::io::stdout().lock();
                let _ = writeln!(o, "@ttu {body}");
                let _ = o.flush();
            }
            Event::UserEvent(Ev::Page(finished, url)) => {
                let (_, logged_in) = cookie_header(&webview);
                emit(&json!({"type": "page", "finished": finished, "url": url, "loggedIn": logged_in}));
            }
            Event::UserEvent(Ev::Cmd(cmd)) => {
                let id = cmd.get("id").cloned().unwrap_or(Value::Null);
                match cmd.get("cmd").and_then(Value::as_str).unwrap_or("") {
                    "call" => {
                        let js = format!("window.__ttu&&window.__ttu.call({id},{cmd})");
                        if let Err(e) = webview.evaluate_script(&js) {
                            emit(&json!({"type": "resp", "id": id, "status": 0, "error": e.to_string()}));
                        }
                    }
                    "pagedata" => {
                        let path = cmd.get("path").cloned().unwrap_or(Value::Null);
                        let _ = webview.evaluate_script(&format!("window.__ttu&&window.__ttu.pagedata({id},{path})"));
                    }
                    "universal" => {
                        let _ = webview.evaluate_script(&format!("window.__ttu&&window.__ttu.universal({id})"));
                    }
                    "cookies" => {
                        let (header, logged_in) = cookie_header(&webview);
                        emit(&json!({"type": "cookies", "id": id, "cookie": header, "loggedIn": logged_in, "ua": UA}));
                    }
                    "show" => set_shown(&webview, &window, true),
                    "hide" => set_shown(&webview, &window, false),
                    "navigate" => {
                        if let Some(u) = cmd.get("url").and_then(Value::as_str) {
                            let _ = webview.load_url(u);
                        }
                    }
                    "eval" => {
                        if let Some(js) = cmd.get("js").and_then(Value::as_str) {
                            let _ = webview.evaluate_script(js);
                        }
                    }
                    "quit" => *control_flow = ControlFlow::Exit,
                    other => eprintln!("ttu-bridge: unknown cmd {other:?}"),
                }
            }
            _ => {}
        }
    });
}
