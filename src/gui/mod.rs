#![allow(clippy::too_many_lines)]
mod actions;
mod dialogs;
pub mod tab;
pub mod uri;
use {
    crate::{CONFIG, HISTORY, PRIVATE, config},
    adw::prelude::{AdwDialogExt, AlertDialogExt, AlertDialogExtManual},
    dialogs::Dialogs,
    gemview::GemView,
    gtk::{
        Application, CssProvider, ResponseType,
        gdk::Display,
        gio::{Cancellable, Notification},
        glib,
        glib::{OptionArg, OptionFlags, char::Char, clone},
        prelude::*,
    },
    mime2ext::mime2ext,
    std::{
        borrow::Cow,
        cell::RefCell,
        fs,
        path::PathBuf,
        rc::{Rc, Weak},
    },
    tab::Tab,
    url::Url,
};

thread_local! {
    /// Every open window. Used to find the window a tab currently belongs to,
    /// since tabs can be dragged from one window to another.
    static GUIS: RefCell<Vec<Weak<Gui>>> = const { RefCell::new(Vec::new()) };
}

#[derive(Clone)]
pub struct Gui {
    window: gtk::ApplicationWindow,
    overview: adw::TabOverview,
    controls_stack: gtk::Stack,
    tab_box: gtk::Box,
    tab_bar: adw::TabBar,
    tab_view: adw::TabView,
    dialogs: Dialogs,
}

impl Default for Gui {
    fn default() -> Self {
        let builder = gtk::Builder::from_string(include_str!("main.ui"));
        let window: gtk::ApplicationWindow = builder.object("mainWindow").unwrap();
        let overview: adw::TabOverview = builder.object("tabOverview").unwrap();
        let controls_stack: gtk::Stack = builder.object("controlsStack").unwrap();
        let tab_box: gtk::Box = builder.object("tabBox").unwrap();
        let tab_bar: adw::TabBar = builder.object("tabBar").unwrap();
        let tab_view: adw::TabView = builder.object("tabView").unwrap();
        let dialogs: Dialogs = Dialogs::init(&window);

        Self {
            window,
            overview,
            controls_stack,
            tab_box,
            tab_bar,
            tab_view,
            dialogs,
        }
    }
}

impl Gui {
    /// Returns the window which currently contains `widget`
    fn for_widget(widget: &impl IsA<gtk::Widget>) -> Option<Rc<Self>> {
        let root = widget.root()?;
        GUIS.with_borrow(|guis| {
            guis.iter()
                .filter_map(Weak::upgrade)
                .find(|gui| gui.window.upcast_ref::<gtk::Root>() == &root)
        })
    }

    fn new_tab(&self, uri: Option<&str>) -> adw::TabPage {
        let newtab = tab::Tab::init();
        newtab.register();
        let page = self.tab_view.append(&newtab.tab());
        newtab.set_page(&page);
        newtab.set_label("New Tab", false);
        let cfg = CONFIG.lock().unwrap().clone();
        let uri = if cfg.general.new_page == config::NewPage::Home && uri.is_none() {
            Some(cfg.general.homepage.as_str())
        } else {
            uri
        }
        .map(str::to_string);
        if let Some(uri) = uri.as_deref() {
            if let Ok(u) = Url::parse(uri) {
                let host = u.host_str().unwrap_or(match u.scheme() {
                    "about" => "New Tab",
                    _ => "Unknown host",
                });
                newtab.set_label(host, false);
            }
            newtab.controls.set_uri(uri);
            newtab.controls.set_reload_button_sensitive(true);
        }
        newtab.connect_signals();
        newtab.viewer.connect_page_load_started(clone!(
            #[strong(rename_to = tab)]
            newtab,
            move |_, uri| {
                tab.set_window_title("[loading]");
                tab.controls.set_uri(&uri);
                tab.set_label("[loading]", true);
                tab.controls.set_reload_button_sensitive(false);
            }
        ));
        newtab.viewer.connect_page_loaded(clone!(
            #[strong(rename_to = tab)]
            newtab,
            move |_, uri| {
                tab.controls.set_uri(&uri);
                tab.controls.set_reload_button_sensitive(true);
                if let Some(gui) = Self::for_widget(&tab.viewer) {
                    gui.update_nav_buttons();
                }
                tab.update_bookmark_editor();
                tab.record_history(&uri);
                if let Ok(url) = Url::parse(uri.as_str()) {
                    let scheme = url.scheme();
                    let host = url.host_str().unwrap_or(match scheme {
                        "file" => "filesystem",
                        "about" => "New Tab",
                        _ => "Unknown host",
                    });
                    tab.set_window_title(host);
                    tab.set_label(host, false);
                }
            }
        ));
        newtab.viewer.connect_page_load_failed(clone!(
            #[strong(rename_to = tab)]
            newtab,
            move |_, err| {
                tab.clear_sensitive();
                tab.controls.set_reload_button_sensitive(true);
                if let Some(gui) = Self::for_widget(&tab.viewer) {
                    gui.update_nav_buttons();
                }
                if err.contains("unsupported-scheme") {
                    if let Ok(url) = Url::parse(tab.viewer.uri().as_str()) {
                        if let Some(host) = url.host_str() {
                            tab.set_label(host, false);
                            tab.set_window_title(host);
                        }
                    }
                    tab.controls.set_uri(tab.viewer.uri().as_str());
                    return;
                }
                tab.set_label("Load failure", false);
                tab.viewer.render_gmi(&format!(
                    "# Page load failure\n\n{}",
                    match err.as_str() {
                        "RelativeUrlWithCannotBeABaseBase" => "Invalid url",
                        s if s.contains(
                            "failed to lookup address information: Name or service not known"
                        ) =>
                        {
                            "Cannot resolve dns for host"
                        }
                        s => s,
                    },
                ));
                tab.set_window_title("page load failed");
            }
        ));
        newtab.viewer.connect_request_new_tab(|viewer, uri| {
            if let Some(gui) = Self::for_widget(viewer) {
                gui.new_tab(Some(&uri));
            }
        });
        if let Some(app) = self.window.application() {
            newtab.viewer.connect_request_new_window(move |_, uri| {
                let gui = build_ui(&app);
                gui.new_tab(Some(&uri));
            });
        }
        newtab.viewer.connect_request_input(clone!(
            #[strong(rename_to = tab)]
            newtab,
            move |_viewer, meta, url| {
                if let Ok(url) = Url::parse(&url) {
                    if let Some(host) = url.host_str() {
                        tab.set_label(host, false);
                        tab.set_window_title(host);
                    }
                }
                tab.controls.set_uri(&url);
                tab.request_input(&meta, url, true);
            }
        ));
        newtab
            .viewer
            .connect_certificate_changed(|viewer, host, fingerprint, expires, url| {
                let expiry = chrono::DateTime::from_timestamp(expires, 0)
                    .map_or_else(|| String::from("unknown"), |d| d.format("%Y-%m-%d").to_string());
                let dlg = adw::AlertDialog::new(
                    Some("Certificate Changed"),
                    Some(&format!(
                        "The certificate presented by {host} does not match the one \
                        trusted previously. The server may have renewed it, or the \
                        connection may be intercepted.\n\nNew fingerprint (SHA-256):\n{}\n\nExpires: {expiry}",
                        tab::format_fingerprint(&fingerprint)
                    )),
                );
                dlg.set_body_use_markup(true);
                dlg.add_responses(&[("cancel", "Cancel"), ("trust", "Trust New Certificate")]);
                dlg.set_response_appearance("trust", adw::ResponseAppearance::Destructive);
                dlg.set_default_response(Some("cancel"));
                dlg.set_close_response("cancel");
                let v = viewer.clone();
                dlg.connect_response(Some("trust"), move |_, _| {
                    match v.trust_certificate(&host, &fingerprint, expires) {
                        Ok(()) => v.visit(&url),
                        Err(e) => eprintln!("Error saving certificate for {host}: {e}"),
                    }
                });
                dlg.present(Some(viewer));
            });
        newtab.viewer.connect_request_input_sensitive(clone!(
            #[strong(rename_to = tab)]
            newtab,
            move |_viewer, meta, url| {
                if let Ok(url) = Url::parse(&url) {
                    if let Some(host) = url.host_str() {
                        tab.set_label(host, false);
                        tab.set_window_title(host);
                    }
                }
                tab.controls.set_uri(&url);
                tab.request_input(&meta, url, false);
            }
        ));
        newtab
            .viewer
            .connect_request_download(|viewer, mime, filename| {
                if let Some(gui) = Self::for_widget(viewer) {
                    gui.download(viewer, &mime, &filename);
                }
            });
        if let Some(uri) = uri {
            newtab.viewer.visit(&uri);
        }
        page
    }

    fn download(&self, viewer: &GemView, mime: &str, filename: &str) {
        let cfg = CONFIG.lock().unwrap();
        let filename = if filename == "download" {
            if let Some(extension) = mime2ext(mime) {
                Cow::from(format!("{}.{}", filename, extension))
            } else {
                Cow::from(filename)
            }
        } else {
            Cow::from(filename)
        };
        let scheme = &cfg.general.download_scheme;
        match scheme {
            config::DownloadScheme::Ask => {
                self.dialogs.save.set_current_name(&filename);
                self.dialogs.save.connect_response(clone!(
                    #[weak]
                    viewer,
                    #[strong(rename_to = gui)]
                    self,
                    move |dlg, response| {
                        match response {
                            gtk::ResponseType::Accept => {
                                if let Some(file) = dlg.file() {
                                    if let Some(path) = file.path() {
                                        match fs::write(&path, &viewer.buffer_content()) {
                                            Ok(_) => gui.send_notification(&format!(
                                                "File saved: {}",
                                                path.display(),
                                            )),
                                            Err(e) => {
                                                gui.send_notification(&format!("Error: {}", e,))
                                            }
                                        }
                                    }
                                }
                                dlg.hide();
                            }
                            _ => dlg.hide(),
                        }
                    }
                ));
                self.dialogs.save.show();
                viewer.reload();
            }
            config::DownloadScheme::Auto => {
                if let Some(location) = &cfg.general.download_location {
                    let mut location = PathBuf::from(location);
                    if !location.exists() {
                        if let Err(e) = fs::create_dir_all(&location) {
                            self.send_notification(&format!("Error: {}", e,));
                            viewer.reload();
                            return;
                        }
                    }
                    location.push(&*filename);
                    match fs::write(&location, &viewer.buffer_content()) {
                        Ok(_) => {
                            self.send_notification(&format!("File saved: {}", location.display()));
                        }
                        Err(e) => self.send_notification(&format!("Error: {}", e,)),
                    }
                    viewer.reload();
                }
            }
        }
    }

    fn send_notification(&self, message: &str) {
        if let Some(application) = self.window.application() {
            let notification = Notification::new(env!("CARGO_PKG_NAME"));
            notification.set_body(Some(message));
            application.send_notification(None, &notification);
        }
    }

    fn current_tab(&self) -> Option<Tab> {
        self.tab_view
            .selected_page()
            .as_ref()
            .and_then(Tab::for_page)
    }

    fn select_tab(&self, num: i32) {
        if num < self.tab_view.n_pages() {
            self.tab_view
                .set_selected_page(&self.tab_view.nth_page(num));
        }
    }

    fn next_tab(&self) {
        if let Some(page) = self.tab_view.selected_page() {
            let pos = self.tab_view.page_position(&page);
            self.select_tab((pos + 1) % self.tab_view.n_pages());
        }
    }

    fn prev_tab(&self) {
        if let Some(page) = self.tab_view.selected_page() {
            let pos = self.tab_view.page_position(&page);
            let pages = self.tab_view.n_pages();
            self.select_tab((pos + pages - 1) % pages);
        }
    }

    fn close_current_tab(&self) {
        if let Some(page) = self.tab_view.selected_page() {
            self.tab_view.close_page(&page);
        }
    }

    /// Opens a new tab in response to the user asking for one, switches to
    /// it and focuses its address bar
    fn open_new_tab(&self) {
        let page = self.new_tab(None);
        self.tab_view.set_selected_page(&page);
        if let Some(tab) = Tab::for_page(&page) {
            tab.controls.addr_bar().grab_focus();
        }
    }

    /// Moves focus to the address bar of the selected tab and selects the
    /// whole address, so typing replaces it
    fn focus_address_bar(&self) {
        if let Some(tab) = self.current_tab() {
            let entry = tab.controls.addr_bar();
            entry.grab_focus();
            entry.select_region(0, -1);
        }
    }

    fn open_tab_overview(&self) {
        self.overview.set_open(true);
    }

    fn reload_current_tab(&self) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(tab) = self.current_tab() {
            tab.viewer.reload();
            Ok(())
        } else {
            Err(String::from("Error getting tab").into())
        }
    }

    fn go_home(&self) -> Result<(), Box<dyn std::error::Error>> {
        let home = CONFIG.lock().unwrap().clone().general.homepage;
        if let Some(tab) = self.current_tab() {
            tab.viewer.visit(&home);
            Ok(())
        } else {
            Err(String::from("Error getting tab").into())
        }
    }

    fn go_previous(&self) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(tab) = self.current_tab() {
            tab.viewer.go_previous();
            Ok(())
        } else {
            Err(String::from("Error getting tab").into())
        }
    }

    fn go_next(&self) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(tab) = self.current_tab() {
            tab.viewer.go_next();
            Ok(())
        } else {
            Err(String::from("Error getting tab").into())
        }
    }

    /// Enables the back and forward buttons in the header bar according to
    /// the history of the selected tab
    fn update_nav_buttons(&self) {
        let tab = self.current_tab();
        for (name, enabled) in [
            (
                "go_previous",
                tab.as_ref().is_some_and(|t| t.viewer.has_previous()),
            ),
            ("go_next", tab.as_ref().is_some_and(|t| t.viewer.has_next())),
        ] {
            if let Some(action) = self
                .window
                .lookup_action(name)
                .and_downcast::<gtk::gio::SimpleAction>()
            {
                action.set_enabled(enabled);
            }
        }
    }

    fn switch_tab(&self) {
        self.update_nav_buttons();
        if let Some(tab) = self.current_tab() {
            self.controls_stack.set_visible_child(&tab.controls);
            let uri = tab.viewer.uri();
            if let Ok(url) = Url::parse(uri.as_str()) {
                tab.set_window_title(url.host_str().unwrap_or(match url.scheme() {
                    "file" => "filesystem",
                    "about" => "New Tab",
                    _ => "Unknown host",
                }));
            }
        }
    }

    fn set_show_tabs(&self, show: &config::ShowTabs) {
        self.tab_bar.set_visible(*show != config::ShowTabs::Never);
        self.tab_bar
            .set_autohide(*show == config::ShowTabs::Multiple);
    }

    /// `AdwTabBar` can only be laid out horizontally, so the left and right
    /// positions fall back to the top.
    fn set_tab_position(&self, pos: &config::TabPosition) {
        let sibling = match pos {
            config::TabPosition::Bottom => Some(self.tab_view.upcast_ref::<gtk::Widget>()),
            _ => None,
        };
        self.tab_box.reorder_child_after(&self.tab_bar, sibling);
    }

    fn set_general(&self, general: &config::General) {
        self.set_show_tabs(&general.show_tabs);
        self.set_tab_position(&general.tab_position);
    }

    fn set_css(&self, colors: &config::Colors) {
        let provider = CssProvider::new();
        let context = self.window.style_context();
        let css = include_str!("gemview.css")
            .replace("NORMAL_FG_COLOR", &colors.fg.to_string())
            .replace("NORMAL_BG_COLOR", &colors.bg.to_string())
            .replace("QUOTE_FG_COLOR", &colors.quote_fg.to_string())
            .replace("QUOTE_BG_COLOR", &colors.quote_bg.to_string())
            .replace("PRE_FG_COLOR", &colors.pre_fg.to_string())
            .replace("PRE_BG_COLOR", &colors.pre_bg.to_string())
            .replace("LINK_COLOR", &colors.link.to_string())
            .replace("HOVER_COLOR", &colors.hover.to_string())
            .replace("DEFAULT_FG_COLOR", &context.color().to_string())
            .replace("ReducedRGBA", "rgba")
            .replace("RGBA", "rgba");
        provider.load_from_data(&css);
        gtk::style_context_add_provider_for_display(
            &Display::default().expect("Cannot connect to display"),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    fn open_bookmarks(&self) {
        if let Some(tab) = self.current_tab() {
            tab.open_bookmarks();
            self.window.set_title(Some(&format!(
                "{}-{} - bookmarks",
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION"),
            )));
        }
    }

    fn open_history(&self) {
        if let Some(tab) = self.current_tab() {
            tab.open_history();
            self.window.set_title(Some(&format!(
                "{}-{} - history",
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION"),
            )));
        }
    }

    fn clear_history(&self) {
        if HISTORY.lock().unwrap().is_empty() {
            self.send_notification("History is already empty");
            return;
        }
        let dlg = adw::AlertDialog::new(
            Some("Clear History?"),
            Some("Every page in your browsing history will be permanently removed."),
        );
        dlg.add_responses(&[("cancel", "Cancel"), ("clear", "Clear History")]);
        dlg.set_response_appearance("clear", adw::ResponseAppearance::Destructive);
        dlg.set_default_response(Some("cancel"));
        dlg.set_close_response("cancel");
        dlg.connect_response(Some("clear"), |_, _| {
            let mut history = HISTORY.lock().unwrap();
            history.clear();
            if let Err(e) = history.save() {
                eprintln!("Error saving history: {e}");
            }
            drop(history);
            for tab in Tab::all() {
                if tab.is_showing_history() {
                    tab.open_history();
                }
            }
        });
        dlg.present(Some(&self.window));
    }

    fn save_page(&self) {
        if let Some(tab) = self.current_tab() {
            let viewer = tab.viewer;
            let uri = viewer.uri();
            let mut filename = if let Some(s) = uri.split('/').next_back() {
                match s {
                    "" => "unknown",
                    _ => s,
                }
            } else {
                "unknown"
            }
            .to_string();
            if !filename.contains('.') {
                let mime = viewer.buffer_mime();
                let ext = if let Some(e) = mime2ext(&mime) {
                    Some(e)
                } else if mime == "text/gemini" {
                    Some("gmi")
                } else {
                    None
                };
                if let Some(ext) = ext {
                    filename.push('.');
                    filename.push_str(ext);
                }
            }
            self.dialogs.save.set_current_name(&filename);
            self.dialogs.save.connect_response(clone!(
                #[weak]
                viewer,
                #[strong(rename_to = gui)]
                self,
                move |dlg, response| {
                    match response {
                        gtk::ResponseType::Accept => {
                            if let Some(file) = dlg.file() {
                                if let Some(path) = file.path() {
                                    match fs::write(&path, &viewer.buffer_content()) {
                                        Ok(_) => gui.send_notification(&format!(
                                            "File saved: {}",
                                            path.display(),
                                        )),
                                        Err(e) => gui.send_notification(&format!("Error: {}", e,)),
                                    }
                                }
                            }
                            dlg.hide();
                        }
                        _ => dlg.hide(),
                    }
                }
            ));
            self.dialogs.save.show();
            viewer.reload();
        }
    }
}

pub fn run() {
    let private = std::env::args().skip(1).take_while(|a| a != "--").any(|a| {
        a == "--private" || (a.starts_with('-') && !a.starts_with("--") && a.contains('p'))
    });
    PRIVATE.store(private, std::sync::atomic::Ordering::Relaxed);
    gtk::gio::resources_register_include!("eva.gresource").expect("Failed to register resources");
    let mut flags = gtk::gio::ApplicationFlags::HANDLES_OPEN;
    if private {
        flags |= gtk::gio::ApplicationFlags::NON_UNIQUE;
    }
    let application = Rc::new(gtk::Application::new(
        Some("com.v8v88v8v88.eva"),
        flags,
    ));

    application.add_main_option(
        "private",
        Char::from(b'p'),
        OptionFlags::NONE,
        OptionArg::None,
        "Do not save history",
        None,
    );

    application.add_main_option(
        "version",
        Char::from(b'v'),
        OptionFlags::NONE,
        OptionArg::None,
        "Display program version",
        None,
    );

    application.connect_handle_local_options(move |_, dict| {
        if dict.contains("version") {
            println!("{}", env!("CARGO_PKG_VERSION"));
            return std::ops::ControlFlow::Break(gtk::glib::ExitCode::SUCCESS);
        }
        std::ops::ControlFlow::Continue(())
    });

    application.connect_startup(|_| {
        if let Err(e) = adw::init() {
            eprintln!("Failed to initialize libadwaita: {e}");
        }
        gtk::Window::set_default_icon_name("com.v8v88v8v88.eva");
    });

    match application.register(Some(&Cancellable::new())) {
        Ok(_) => {}
        Err(e) => eprintln!("{}", e),
    };

    application.connect_open(move |app, addr, _| {
        let gui = build_ui(app);
        for uri in addr {
            gui.new_tab(Some(&uri.uri()));
        }
    });
    application.connect_activate(|app| {
        let gui = build_ui(app);
        gui.new_tab(None);
    });
    application.run();
}

/// Removes `widget` from the `GtkStack` it is in, if any
fn remove_from_stack(widget: &impl IsA<gtk::Widget>) {
    if let Some(stack) = widget.parent().and_downcast::<gtk::Stack>() {
        stack.remove(widget);
    }
}

pub fn build_ui(app: &Application) -> Rc<Gui> {
    let gui = Rc::new(Gui::default());
    actions::add(&gui, app);
    let config = CONFIG.lock().unwrap().clone();
    gui.set_css(&config.colors);
    gui.window.set_application(Some(app));
    GUIS.with_borrow_mut(|guis| {
        guis.retain(|gui| gui.strong_count() > 0);
        guis.push(Rc::downgrade(&gui));
    });
    // Each tab's navigation controls live in this window's header bar, so
    // they have to follow the tab when it is added, dragged in from another
    // window, or closed
    gui.tab_view.connect_page_attached(clone!(
        #[weak]
        gui,
        move |_, page, _| {
            if let Some(tab) = Tab::for_page(page) {
                remove_from_stack(&tab.controls);
                gui.controls_stack.add_child(&tab.controls);
            }
        }
    ));
    gui.tab_view.connect_close_page(|_, page| {
        if let Some(tab) = Tab::for_page(page) {
            remove_from_stack(&tab.controls);
        }
        Tab::unregister(&page.child().widget_name());
        glib::Propagation::Proceed
    });
    gui.tab_view.connect_page_detached(clone!(
        #[weak]
        gui,
        move |view, _, _| {
            if view.n_pages() == 0 {
                gui.window.close();
            }
        }
    ));
    gui.tab_view.connect_selected_page_notify(clone!(
        #[weak]
        gui,
        move |_| {
            gui.switch_tab();
        }
    ));
    gui.overview.connect_create_tab(clone!(
        #[weak]
        gui,
        #[upgrade_or_panic]
        move |_| gui.new_tab(None)
    ));
    gui.window.connect_close_request(clone!(
        #[weak]
        gui,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_| {
            for i in 0..gui.tab_view.n_pages() {
                Tab::unregister(&gui.tab_view.nth_page(i).child().widget_name());
            }
            glib::Propagation::Proceed
        }
    ));
    gui.dialogs.preferences.connect_response(clone!(
        #[weak]
        gui,
        move |dlg, res| {
            if res == ResponseType::Accept {
                if let Some(cfg) = gui.dialogs.preferences.config() {
                    *CONFIG.lock().unwrap() = cfg.clone();
                    if let Err(e) = cfg.save_to_file(&config::get_config_file()) {
                        eprintln!("{}", e);
                    }
                    gui.set_general(&cfg.general);
                    gui.set_css(&cfg.colors);
                    for tab in Tab::all() {
                        tab.set_fonts();
                    }
                } else {
                    gui.dialogs.preferences.load_config();
                }
            }
            dlg.hide();
        }
    ));
    gui.set_general(&config.general);

    gui.window.show();
    gui
}
