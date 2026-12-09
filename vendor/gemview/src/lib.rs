#![warn(clippy::all, clippy::pedantic)]
#![allow(clippy::missing_panics_doc)]
#![doc = include_str!("../README.md")]

use {
    glib::{Object, Propagation},
    gtk::{
        gdk_pixbuf::Pixbuf,
        gio::{Cancellable, MemoryInputStream, Menu, MenuItem, SimpleAction, SimpleActionGroup},
        glib,
        pango::FontDescription,
        prelude::*,
        subclass::prelude::*,
    },
    std::{borrow::Cow, path::PathBuf},
    textwrap::fill,
    url::Url,
};

mod imp;
mod traits;
mod upload;
use traits::ToLabel;

use {
    bucky::data::{Data, DataUrl, MimeType},
    bucky::file,
    bucky::finger,
    bucky::gemini::{self, parser::GemtextNode},
    bucky::gopher::{self, GopherMap},
    bucky::prelude::{Content, Input, RequestError, Response},
    bucky::spartan,
};

const MAX_REDIRECTS: u8 = 5;

#[derive(Clone, Copy)]
enum TextSize {
    Paragraph,
    H1,
    H2,
    H3,
}

glib::wrapper! {
/// The gemini browser widget is a subclass of the `TextView` widget which
/// has been customized for browsing [geminispace](https://gemini.circumlunar.space).
pub struct GemView(ObjectSubclass<imp::GemView>)
    @extends gtk::TextView, gtk::Widget,
    @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Scrollable;
}

impl Default for GemView {
    fn default() -> Self {
        Self::new()
    }
}

impl GemView {
    #[allow(clippy::must_use_candidate)]
    pub fn new() -> Self {
        Object::builder()
            .property("margin-start", &45.to_value())
            .property("margin-end", &45.to_value())
            .property("margin-top", &25.to_value())
            .property("margin-bottom", &25.to_value())
            .property("wrap-mode", gtk::WrapMode::Word)
            .build()
    }

    #[allow(clippy::must_use_candidate)]
    pub fn with_label(label: &str) -> Self {
        Object::builder()
            .property("label", label)
            .property("margin-start", &45.to_value())
            .property("margin-end", &45.to_value())
            .property("margin-top", &25.to_value())
            .property("margin-bottom", &25.to_value())
            .property("wrap-mode", gtk::WrapMode::Word)
            .build()
    }

    fn bind_properties(&self) {
        self.bind_property("font-paragraph", &self.paragraph_tag(), "font")
            .build();
        self.bind_property("font-h1", &self.h1_tag(), "font")
            .build();
        self.bind_property("font-h2", &self.h2_tag(), "font")
            .build();
        self.bind_property("font-h3", &self.h3_tag(), "font")
            .build();
    }

    fn add_actions(&self) {
        let request_new_tab = SimpleAction::new("request-new-tab", Some(glib::VariantTy::STRING));
        let request_new_window =
            SimpleAction::new("request-new-window", Some(glib::VariantTy::STRING));
        let group = SimpleActionGroup::new();
        group.add_action(&request_new_tab);
        group.add_action(&request_new_window);
        let viewer = self.clone();
        request_new_tab.connect_activate(move |_, url| {
            if let Some(url) = url {
                if let Some(url) = url.get::<String>() {
                    if let Ok(url) = urlencoding::decode(&url) {
                        if let Ok(url) = viewer.absolute_url(&url) {
                            viewer.emit_by_name::<()>("request-new-tab", &[&url.to_string()]);
                        }
                    }
                }
            }
        });
        let viewer = self.clone();
        request_new_window.connect_activate(move |_, url| {
            if let Some(url) = url {
                if let Some(url) = url.get::<String>() {
                    if let Ok(url) = urlencoding::decode(&url) {
                        if let Ok(url) = viewer.absolute_url(&url) {
                            viewer.emit_by_name::<()>("request-new-window", &[&url.to_string()]);
                        }
                    }
                }
            }
        });
        self.insert_action_group("viewer", Some(&group));
    }

    #[must_use]
    /// Returns the current uri
    pub fn uri(&self) -> String {
        self.imp().history.borrow().uri.clone()
    }

    /// Sets the current uri
    pub fn set_uri(&self, uri: &str) {
        self.imp().history.borrow_mut().uri = String::from(uri);
    }

    /// Visits the previous page, if there is one
    fn previous(&self) -> Option<String> {
        self.imp().history.borrow_mut().previous()
    }

    #[must_use]
    /// Returns `true` if there are any items in the `back` history list
    pub fn has_previous(&self) -> bool {
        self.imp().history.borrow().has_previous()
    }

    /// If there are any items in the `back` history list, retrieves the most
    /// recent one and visits that uri
    pub fn go_previous(&self) {
        if let Some(uri) = self.previous() {
            self.load(&uri);
        }
    }

    fn next(&self) -> Option<String> {
        let imp = self.imp();
        imp.history.borrow_mut().next()
    }

    #[must_use]
    /// Returns `true` if there are any items in the `forward` history list
    pub fn has_next(&self) -> bool {
        self.imp().history.borrow().has_next()
    }

    /// If there are any items in the `forward` history list, retrieves the most
    /// recent item and visits that uri
    pub fn go_next(&self) {
        if let Some(uri) = self.next() {
            self.load(&uri);
        }
    }

    fn fail_load(&self, url: &str, err: String) {
        self.append_history(url);
        self.emit_by_name::<()>("page-load-failed", &[&err]);
    }

    /// Manually appends an item into the browser's history. Normally this function
    /// will not need to be called directly.
    pub fn append_history(&self, uri: &str) {
        let current = self.uri();
        if current != uri {
            self.imp().history.borrow_mut().append(uri.to_string());
        }
    }

    #[must_use]
    /// Get the `MimeType` of the current file
    pub fn buffer_mime(&self) -> String {
        self.imp().buffer.borrow().mime.clone()
    }

    /// Set the `MimeType` of the current file. Normally this function will not
    /// need to be called directly.
    pub fn set_buffer_mime(&self, mime: &str) {
        self.imp().buffer.borrow_mut().mime = mime.to_string();
    }

    #[must_use]
    /// Get the contents of the buffer. Can be used to save the current page
    /// source.
    pub fn buffer_content(&self) -> Vec<u8> {
        self.imp().buffer.borrow().content.clone()
    }

    /// Set the contents of the buffer. Normally this function will not need to
    /// be called directly
    pub fn set_buffer_content(&self, content: &[u8]) {
        self.imp().buffer.borrow_mut().content = content.to_vec();
    }

    fn get_iter(&self) -> (gtk::TextBuffer, gtk::TextIter) {
        let buf = gtk::prelude::TextViewExt::buffer(self);
        let iter = buf.end_iter();
        (buf, iter)
    }

    /// Renders plain text
    pub fn render_text(&self, data: &str) {
        self.clear();
        let (buf, mut iter) = self.get_iter();
        let prebox = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .halign(gtk::Align::Fill)
            .margin_bottom(8)
            .margin_top(8)
            .margin_start(8)
            .margin_end(8)
            .css_classes(vec!["preformatted".to_string()])
            .build();
        let anchor = buf.create_child_anchor(&mut iter);
        self.add_child_at_anchor(&prebox, &anchor);
        let text = glib::markup_escape_text(data);
        let font = self.font_pre();
        let label = gtk::Label::builder()
            .use_markup(true)
            .css_classes(vec!["preformatted".to_string()])
            .label(format!("<span font=\"{font}\">{text}</span>"))
            .build();
        prebox.append(&label);
    }

    /// Renders a Vec<u8> into an image
    pub fn render_image_from_bytes(&self, bytes: &Vec<u8>) {
        let bytes = gtk::glib::Bytes::from(bytes);
        let stream = MemoryInputStream::from_bytes(&bytes);
        let width = gtk::prelude::WidgetExt::width(self);
        if let Ok(pixbuf) =
            Pixbuf::from_stream_at_scale(&stream, width, -1, true, Option::<&Cancellable>::None)
        {
            let _img = self.render_pixbuf(&pixbuf);
        }
    }

    /// Renders a [`gtk::gdk_pixbuf::Pixbuf`]
    fn render_pixbuf(&self, pixbuf: &gtk::gdk_pixbuf::Pixbuf) -> gtk::Image {
        self.clear();
        let (buf, mut iter) = self.get_iter();
        let format = if pixbuf.has_alpha() {
            gtk::gdk::MemoryFormat::R8g8b8a8
        } else {
            gtk::gdk::MemoryFormat::R8g8b8
        };
        let texture = gtk::gdk::MemoryTexture::new(
            pixbuf.width(),
            pixbuf.height(),
            format,
            &pixbuf.read_pixel_bytes(),
            pixbuf.rowstride() as usize,
        );
        let image = gtk::Image::from_paintable(Some(&texture));
        image.set_hexpand(true);
        image.set_halign(gtk::Align::Fill);
        image.set_css_classes(&["image"]);
        buf.insert_paintable(&mut iter, &image.paintable().unwrap());
        image
    }

    /// Renders the given `&str` as a gemtext document
    pub fn render_gmi(&self, data: &str) {
        self.clear();
        let nodes = gemini::parser::Parser::default().parse(data);
        for node in nodes {
            match node {
                GemtextNode::Text(text) => {
                    self.insert_text_block(text, TextSize::Paragraph);
                }
                GemtextNode::H1(text) => {
                    self.insert_text_block(text, TextSize::H1);
                }
                GemtextNode::H2(text) => {
                    self.insert_text_block(text, TextSize::H2);
                }
                GemtextNode::H3(text) => {
                    self.insert_text_block(text, TextSize::H3);
                }
                GemtextNode::ListItem(text) => {
                    self.insert_list_item(text);
                }
                GemtextNode::Link(link) => {
                    self.insert_link(link.url, link.display);
                }
                GemtextNode::Prompt(link) => {
                    self.insert_prompt_link(link.url, link.display);
                }
                GemtextNode::Blockquote(text) => {
                    let font = self.font_quote();
                    let (buf, mut iter) = self.get_iter();
                    let anchor = buf.create_child_anchor(&mut iter);
                    let quotebox = gtk::Box::builder()
                        .orientation(gtk::Orientation::Vertical)
                        .hexpand(true)
                        .halign(gtk::Align::Fill)
                        .margin_bottom(8)
                        .margin_top(8)
                        .margin_start(8)
                        .margin_end(8)
                        .css_classes(vec!["blockquote".to_string()])
                        .build();
                    let label = gtk::Label::builder()
                        .selectable(true)
                        .use_markup(true)
                        .css_classes(vec!["blockquote".to_string()])
                        .label(&format!(
                            "<span font=\"{font}\">{}</span>",
                            self.wrap_text(
                                &text,
                                FontDescription::from_string(&self.font_paragraph()).size()
                            ),
                        ))
                        .build();
                    quotebox.append(&label);
                    self.add_child_at_anchor(&quotebox, &anchor);
                    iter = buf.end_iter();
                    buf.insert(&mut iter, "\n");
                }
                GemtextNode::Preformatted(text, _) => {
                    let prebox = gtk::Box::builder()
                        .orientation(gtk::Orientation::Vertical)
                        .hexpand(true)
                        .halign(gtk::Align::Fill)
                        .margin_bottom(8)
                        .margin_top(8)
                        .margin_start(8)
                        .margin_end(8)
                        .css_classes(vec!["preformatted".to_string()])
                        .build();
                    let (buf, mut iter) = self.get_iter();
                    let anchor = buf.create_child_anchor(&mut iter);
                    self.add_child_at_anchor(&prebox, &anchor);
                    let font = self.font_pre();
                    let label = gtk::Label::builder()
                        .selectable(true)
                        .use_markup(true)
                        .css_classes(vec!["preformatted".to_string()])
                        .label(&format!(
                            "<span font=\"{font}\">{}</span>",
                            glib::markup_escape_text(&text)
                        ))
                        .build();
                    prebox.append(&label);
                    iter = buf.end_iter();
                    buf.insert(&mut iter, "\n");
                }
            }
        }
    }

    fn insert_text_block(&self, text: &str, size: TextSize) {
        let (buf, mut iter) = self.get_iter();
        let tag = match size {
            TextSize::Paragraph => self.imp().paragraph_tag.borrow(),
            TextSize::H1 => self.imp().h1_tag.borrow(),
            TextSize::H2 => self.imp().h2_tag.borrow(),
            TextSize::H3 => self.imp().h3_tag.borrow(),
        };
        buf.insert_with_tags(&mut iter, text, &[&tag]);
        iter = buf.end_iter();
        buf.insert(&mut iter, "\n");
    }

    fn insert_list_item(&self, text: &str) {
        let (buf, mut iter) = self.get_iter();
        let tag = self.imp().paragraph_tag.borrow();
        buf.insert_with_tags(&mut iter, &format!("  • {text}"), &[&tag]);
        iter = buf.end_iter();
        buf.insert(&mut iter, "\n");
    }

    fn insert_link(&self, link: &str, text: Option<String>) {
        let u = self.uri();
        let (old, _) = u.split_once(':').unwrap_or(("gemini", ""));
        let (scheme, _) = link.split_once(':').unwrap_or((old, ""));
        let start = match scheme {
            "gemini" => "<span color=\"#0000ff\"> 🛰️  </span>",
            "titan" => "<span color=\"#0000ff\"> 📤  </span>",
            "spartan" => "<span color=\"#0000ff\"> 🗡️ </span>",
            "gopher" => "<span color=\"#00ff00\"> 🕳️  </span>",
            "finger" => "<span color=\"#00ffff\"> 👉 </span>",
            "data" => "<span color=\"#ff00ff\"> 📊 </span>",
            "http" | "https" => "<span color=\"#ff0000\"> 🌐  </span>",
            "mailto" => "<span color=\"#ffff00\"> ✉️ </span>",
            "file" => "<span color=\"#0000ff\"> 🗄️ </span>",
            _ => "<span color=\"#ffff00\"> 🌐  </span>",
        };
        let label = self.insert_gmi_link_markup_label(start, link, text);
        label.set_extra_menu(Some(&Self::context_menu(link)));
        let viewer = self.clone();
        label.connect_activate_link(move |_, link| {
            viewer.visit(link);
            Propagation::Stop
        });
    }

    fn insert_prompt_link(&self, link: &str, text: Option<String>) {
        match self.uri().split_once(':') {
            Some((s, _)) if s == "spartan" => {
                let start = "<span color=\"#0000ff\"> 📤  </span>";
                let label = self.insert_gmi_link_markup_label(start, link, text);
                let viewer = self.clone();
                label.connect_activate_link(move |_, link| {
                    let url = if let Some(("spartan", _)) = link.split_once(':') {
                        link.to_string()
                    } else {
                        let u = viewer.uri();
                        let u = Url::parse(&u).unwrap();
                        u.join(link).unwrap().to_string()
                    };
                    viewer.set_uri(&url);
                    viewer.emit_by_name::<()>("request-upload", &[&url]);
                    Propagation::Stop
                });
            }
            _ => {
                let text = if let Some(t) = text {
                    Cow::from(format!("=: {link} {t}"))
                } else {
                    Cow::from(link)
                };
                self.insert_text_block(&text, TextSize::Paragraph);
            }
        }
    }

    fn insert_gmi_link_markup_label(
        &self,
        start: &str,
        link: &str,
        text: Option<String>,
    ) -> gtk::Label {
        let (buf, mut iter) = self.get_iter();
        let link = link.replace('&', "&amp;");
        let anchor = buf.create_child_anchor(&mut iter);
        let label = gtk::Label::builder()
            .use_markup(true)
            .label(format!(
                "{}<span font=\"{}\"><a href=\"{}\">{}</a></span>",
                start,
                self.font_paragraph(),
                &link,
                match text {
                    Some(t) => self.wrap_text(
                        &t,
                        FontDescription::from_string(&self.font_paragraph()).size()
                    ),
                    None => self.wrap_text(
                        &link,
                        FontDescription::from_string(&self.font_paragraph()).size()
                    ),
                },
            ))
            .tooltip_text(if link.len() < 80 {
                link
            } else {
                format!("{}...", &link[..80])
            })
            .build();
        label.set_cursor_from_name(Some("pointer"));
        self.add_child_at_anchor(&label, &anchor);
        iter = buf.end_iter();
        buf.insert(&mut iter, "\n");
        label
    }

    /// Renders a `GopherMap`
    fn render_gopher(&self, content: &Content) {
        self.clear();
        let buf = gtk::prelude::TextViewExt::buffer(self);
        let mut iter;
        for line in content.parse() {
            iter = buf.end_iter();
            match line {
                gopher::parser::LineType::Text(text) => {
                    buf.insert_markup(
                        &mut iter,
                        &format!(
                            "<span font=\"{}\">{}</span>\n",
                            &self.font_pre(),
                            glib::markup_escape_text(&text)
                        ),
                    );
                }
                gopher::parser::LineType::Link(link) => {
                    let label = link.to_label(&FontDescription::from_string(&self.font_pre()));
                    self.insert_gopher_link(&label);
                    label.set_extra_menu(Some(&Self::context_menu(&link.to_string())));
                    let viewer = self.clone();
                    label.connect_activate_link(move |_, link| {
                        viewer.visit(link);
                        Propagation::Stop
                    });
                }
                gopher::parser::LineType::Query(link) => {
                    let label = link.to_label(&FontDescription::from_string(&self.font_pre()));
                    self.insert_gopher_link(&label);
                    let viewer = self.clone();
                    label.connect_activate_link(move |_, link| {
                        viewer.emit_by_name::<()>(
                            "request-input",
                            &[&String::from("Enter query"), &link],
                        );
                        Propagation::Stop
                    });
                }
                gopher::parser::LineType::Http(link) => {
                    let label = link.to_label(&FontDescription::from_string(&self.font_pre()));
                    self.insert_gopher_link(&label);
                    label.set_extra_menu(Some(&Self::context_menu(&link.url)));
                    let viewer = self.clone();
                    label.connect_activate_link(move |_, link| {
                        viewer.visit(link);
                        Propagation::Stop
                    });
                }
            }
        }
    }

    fn insert_gopher_link(&self, label: &gtk::Label) {
        let (buf, mut iter) = self.get_iter();
        let anchor = buf.create_child_anchor(&mut iter);
        self.add_child_at_anchor(label, &anchor);
        iter = buf.end_iter();
        buf.insert(&mut iter, "\n");
    }

    fn context_menu(link: &str) -> Menu {
        let menu = Menu::new();
        let url = urlencoding::encode(link);
        let action_name = format!("viewer.request-new-tab('{}')", &url);
        let in_tab = MenuItem::new(Some("Open in new tab"), Some(&action_name));
        let action_name = format!("viewer.request-new-window('{}')", &url);
        let in_window = MenuItem::new(Some("Open in new window"), Some(&action_name));
        menu.append_item(&in_tab);
        menu.append_item(&in_window);
        menu
    }

    /// Clears the text buffer
    pub fn clear(&self) {
        let old = gtk::prelude::TextViewExt::buffer(self);
        let new = gtk::TextBuffer::new(Some(&old.tag_table()));
        gtk::prelude::TextViewExt::set_buffer(self, Some(&new));
    }

    fn absolute_url(&self, url: &str) -> Result<Url, Box<dyn std::error::Error>> {
        match Url::parse(url) {
            Ok(u) => match u.scheme() {
                "about" | "gemini" | "titan" | "mercury" | "data" | "gopher" | "finger"
                | "file" | "spartan" => Ok(u),
                s => {
                    self.emit_by_name::<()>("request-unsupported-scheme", &[&url.to_string()]);
                    Err(format!("unsupported-scheme: {s}").into())
                }
            },
            Err(e) => match e {
                url::ParseError::RelativeUrlWithoutBase => {
                    let origin = url::Url::parse(&self.uri())?;
                    let new = origin.join(url)?;
                    Ok(new)
                }
                _ => Err(e.into()),
            },
        }
    }

    /// Parse the given uri and then visits the page
    pub fn visit(&self, addr: &str) {
        self.load(addr);
    }

    fn load(&self, addr: &str) {
        self.emit_by_name::<()>("page-load-started", &[&addr]);
        let url = match self.absolute_url(addr) {
            Ok(s) => s,
            Err(e) => {
                let estr = format!("{e:?}");
                self.emit_by_name::<()>("page-load-failed", &[&estr]);
                return;
            }
        };
        match url.scheme() {
            "about" => self.load_about(&url),
            "data" => self.load_data(&url),
            "gemini" => self.load_gemini(url),
            "titan" => self.load_titan(url),
            "gopher" => self.load_gopher(url),
            "file" => self.load_file(&url),
            "finger" => self.load_finger(url),
            "spartan" => self.load_spartan(url),
            _ => {}
        }
    }

    /// Handles `about:` pages internally, so they are never handed to the
    /// desktop to open
    fn load_about(&self, url: &Url) {
        // `about:///blank` is how GIO passes along `about:blank`
        if url.path().trim_start_matches('/') == "blank" {
            let url = url.to_string();
            self.append_history(&url);
            self.clear();
            self.emit_by_name::<()>("page-loaded", &[&url]);
        } else {
            self.fail_load(&url.to_string(), format!("Unknown page: {url}"));
        }
    }

    fn load_data(&self, url: &Url) {
        let data = match DataUrl::try_from(url.to_string().as_str()) {
            Ok(d) => d,
            Err(e) => {
                self.fail_load(&url.to_string(), format!("{e:?}"));
                return;
            }
        };
        match data.mime() {
            MimeType::TextPlain => match data.decode() {
                Ok(Data::Text(payload)) => {
                    let url = url.to_string();
                    self.append_history(&url);
                    self.set_buffer_mime("text/plain");
                    self.set_buffer_content(payload.as_bytes());
                    self.render_text(&payload);
                    self.emit_by_name::<()>("page-loaded", &[&url]);
                }
                _ => unreachable!(),
            },
            MimeType::TextGemini => match data.decode() {
                Ok(Data::Text(payload)) => {
                    let url = url.to_string();
                    self.append_history(&url);
                    self.set_buffer_mime("text/gemini");
                    self.set_buffer_content(payload.as_bytes());
                    self.render_gmi(&payload);
                    self.emit_by_name::<()>("page-loaded", &[&url]);
                }
                _ => unreachable!(),
            },
            MimeType::ImagePng
            | MimeType::ImageJpeg
            | MimeType::ImageSvg
            | MimeType::ImageOther => match data.decode() {
                Ok(Data::Bytes(payload)) => {
                    let url = url.to_string();
                    self.append_history(&url);
                    self.set_buffer_mime(match data.mime() {
                        MimeType::ImageJpeg => "image/jpeg",
                        MimeType::ImageSvg => "image/svg+xml",
                        MimeType::ImagePng => "image/png",
                        MimeType::ImageOther => "image/other",
                        _ => unreachable!(),
                    });
                    self.set_buffer_content(&payload);
                    self.render_image_from_bytes(&payload);
                    self.emit_by_name::<()>("page-loaded", &[&url]);
                }
                _ => unreachable!(),
            },
            MimeType::Unknown => {
                self.fail_load(&url.to_string(), "unrecognized data type".to_string());
            }
        }
    }

    fn load_file(&self, url: &Url) {
        let path = PathBuf::from(url.path());
        if let Some(mime) = tree_magic_mini::from_filepath(&path) {
            if !mime.starts_with("text/")
                && !mime.starts_with("image/")
                && mime != "inode/directory"
            {
                // Not something we can display; open it in the default
                // application through the OpenURI portal
                let window = self.root().and_downcast::<gtk::Window>();
                gtk::FileLauncher::new(Some(&gtk::gio::File::for_path(&path))).launch(
                    window.as_ref(),
                    gtk::gio::Cancellable::NONE,
                    |res| {
                        if let Err(e) = res {
                            eprintln!("{e}");
                        }
                    },
                );
                self.emit_by_name::<()>("page-loaded", &[&url.to_string()]);
                return;
            }
        }
        if let Ok(content) = file::try_open(url) {
            match content.mime {
                s if s.starts_with("text/gemini") => {
                    let url = url.to_string();
                    self.append_history(&url);
                    self.set_buffer_mime(&s);
                    self.set_buffer_content(&content.bytes);
                    self.render_gmi(&String::from_utf8_lossy(&content.bytes));
                    self.emit_by_name::<()>("page-loaded", &[&url]);
                }
                s if s.starts_with("text/") => {
                    let url = url.to_string();
                    self.append_history(&url);
                    self.set_buffer_mime(&s);
                    self.set_buffer_content(&content.bytes);
                    self.render_text(&String::from_utf8_lossy(&content.bytes));
                    self.emit_by_name::<()>("page-loaded", &[&url]);
                }
                s if s.starts_with("image/") => {
                    let url = url.to_string();
                    self.append_history(&url);
                    self.set_buffer_mime(&s);
                    self.set_buffer_content(&content.bytes);
                    self.render_image_from_bytes(&content.bytes);
                    self.emit_by_name::<()>("page-loaded", &[&url]);
                }
                _ => {}
            }
        }
    }

    fn load_gopher(&self, url: Url) {
        let req = url.clone();
        self.spawn_request(
            move || match gopher::request(&req) {
                Ok(content) => Response::Success(content),
                Err(error) => Response::Error(format!("{error:?}")),
            },
            move |viewer, response| match response {
                Response::Success(content) => {
                    viewer.set_buffer_mime(&content.mime);
                    viewer.set_buffer_content(&content.bytes);
                    if content.mime.starts_with("text") {
                        let url = url.to_string();
                        viewer.append_history(&url);
                        if content.is_map() {
                            viewer.render_gopher(&content);
                        } else {
                            viewer.render_text(&String::from_utf8_lossy(&content.bytes));
                        }
                        viewer.emit_by_name::<()>("page-loaded", &[&url]);
                    } else if content.mime.starts_with("image") {
                        let url = url.to_string();
                        viewer.append_history(&url);
                        viewer.render_image_from_bytes(&content.bytes);
                        viewer.emit_by_name::<()>("page-loaded", &[&url]);
                    } else {
                        let filename = if let Some(segments) = url.path_segments() {
                            segments.last().unwrap_or("download")
                        } else {
                            "download"
                        }
                        .to_string();

                        viewer.emit_by_name::<()>("request-download", &[&content.mime, &filename]);
                    }
                }
                Response::Error(err) => {
                    viewer.fail_load(&url.to_string(), err);
                }
                _ => unreachable!(),
            },
        );
    }

    fn load_finger(&self, url: Url) {
        let req = url.clone();
        self.spawn_request(
            move || match finger::request(&req) {
                Ok(content) => Response::Success(content),
                Err(error) => Response::Error(format!("{error:?}")),
            },
            move |viewer, response| match response {
                Response::Success(content) => {
                    let url = url.to_string();
                    viewer.append_history(&url);
                    viewer.set_buffer_mime(&content.mime);
                    viewer.set_buffer_content(&content.bytes);
                    viewer.render_text(&String::from_utf8_lossy(&content.bytes));
                    viewer.emit_by_name::<()>("page-loaded", &[&url]);
                }
                Response::Error(err) => {
                    viewer.fail_load(&url.to_string(), err);
                }
                _ => unreachable!(),
            },
        );
    }

    fn load_spartan(&self, url: Url) {
        let u = url.clone();
        self.spawn_request(
            move || {
                let mut url = u;
                loop {
                    let response = match spartan::request(&url) {
                        Ok(r) => r,
                        Err(error) => break Response::Error(format!("{error:?}")),
                    };
                    let msg = response.into_message(&mut url);
                    if let Response::Redirect(_) = msg {
                        continue;
                    };
                    break msg;
                }
            },
            move |viewer, response| match response {
                Response::Success(content) => {
                    viewer.process_gemini_response_success(&content, &url);
                }
                Response::Error(estr) => {
                    viewer.fail_load(&url.to_string(), estr);
                }
                _ => unreachable!(),
            },
        );
    }

    pub fn post_spartan(&self, url: Url, data: Vec<u8>) {
        let u = url.clone();
        self.spawn_request(
            move || {
                let mut url = u;
                loop {
                    let response = match spartan::post(&url, &data) {
                        Ok(r) => r,
                        Err(error) => break Response::Error(format!("{error:?}")),
                    };
                    let msg = response.into_message(&mut url);
                    if let Response::Redirect(_) = msg {
                        continue;
                    };
                    break msg;
                }
            },
            move |viewer, response| match response {
                Response::Success(content) => {
                    viewer.process_gemini_response_success(&content, &url);
                }
                Response::Redirect(_s) => {}
                Response::Error(estr) => {
                    viewer.emit_by_name::<()>("page-load-failed", &[&estr]);
                }
                Response::RequestInput(_)
                | Response::CertificateChanged { .. }
                | Response::CertificateRequired { .. } => unreachable!(),
            },
        );
    }

    /// Uploads a file to a Titan URL using Gemini's TLS and TOFU trust store.
    pub fn post_titan(&self, url: Url, data: Vec<u8>, mime: String, token: String) {
        let req_url = url.clone();
        let known_hosts = PathBuf::from(self.known_hosts());
        let client_certs = PathBuf::from(self.client_certs());
        self.spawn_request(
            move || match gemini::titan::upload(
                &req_url,
                &data,
                &mime,
                (!token.is_empty()).then_some(token.as_str()),
                &known_hosts,
                Some(&client_certs),
            ) {
                Ok(response) => match response.status {
                    gemini::protocol::StatusCode::Success(_) => {
                        let mime = if response.meta.starts_with("text/gemini") {
                            String::from("text/gemini")
                        } else if let Some((mime, _)) = response.meta.split_once(';') {
                            String::from(mime)
                        } else {
                            response.meta
                        };
                        Response::Success(Content {
                            url: Some(req_url.to_string()),
                            mime,
                            bytes: response.data,
                        })
                    }
                    gemini::protocol::StatusCode::Redirect(_) => Response::Redirect(response.meta),
                    gemini::protocol::StatusCode::ClientCertRequired(_) => {
                        Response::CertificateRequired {
                            host: req_url.host_str().unwrap_or_default().to_string(),
                            url: req_url.to_string(),
                            meta: response.meta,
                            code: u8::from(response.status),
                        }
                    }
                    status => Response::Error(gemini_error(status, &response.meta)),
                },
                Err(RequestError::CertificateChanged {
                    host,
                    fingerprint,
                    expires,
                }) => Response::CertificateChanged {
                    host,
                    fingerprint,
                    expires,
                },
                Err(error) => Response::Error(format!("{error}")),
            },
            move |viewer, response| match response {
                Response::Success(content) => {
                    viewer.process_gemini_response_success(&content, &url);
                }
                Response::Redirect(target) => match url.join(target.trim()) {
                    Ok(next) if next.scheme() == "gemini" => viewer.visit(next.as_str()),
                    Ok(next) => {
                        viewer.fail_load(
                            &url.to_string(),
                            format!("The upload redirects to {next}, outside Gemini"),
                        );
                        viewer.emit_by_name::<()>(
                            "request-cross-protocol-redirect",
                            &[&url.to_string(), &next.to_string()],
                        );
                    }
                    Err(error) => viewer.fail_load(&url.to_string(), format!("{error}")),
                },
                Response::CertificateChanged {
                    host,
                    fingerprint,
                    expires,
                } => {
                    viewer.fail_load(
                        &url.to_string(),
                        format!("The certificate for {host} has changed"),
                    );
                    viewer.emit_by_name::<()>(
                        "certificate-changed",
                        &[&host, &fingerprint, &expires, &url.to_string()],
                    );
                }
                Response::CertificateRequired {
                    host,
                    url: final_url,
                    meta,
                    code,
                } => {
                    let status = gemini::protocol::StatusCode::ClientCertRequired(code % 10);
                    viewer.fail_load(&final_url, gemini_error(status, &meta));
                    let has_cert = Url::parse(&final_url)
                        .is_ok_and(|u| viewer.client_certificate_scope(&u).is_some());
                    viewer.emit_by_name::<()>(
                        "certificate-required",
                        &[&host, &meta, &code, &has_cert, &final_url],
                    );
                }
                Response::Error(error) => viewer.fail_load(&url.to_string(), error),
                Response::RequestInput(_) => unreachable!(),
            },
        );
    }

    fn load_titan(&self, url: Url) {
        let uri = url.to_string();
        self.append_history(&uri);
        self.emit_by_name::<()>("request-titan-upload", &[&uri]);
    }

    fn load_gemini(&self, url: Url) {
        let u = url.clone();
        let known_hosts = PathBuf::from(self.known_hosts());
        let client_certs = PathBuf::from(self.client_certs());
        self.spawn_request(
            move || {
                let mut url = u;
                let mut redirects = 0;
                loop {
                    let response =
                        match gemini::request::request(&url, &known_hosts, Some(&client_certs)) {
                            Ok(r) => r,
                            Err(RequestError::CertificateChanged {
                                host,
                                fingerprint,
                                expires,
                            }) => {
                                break Response::CertificateChanged {
                                    host,
                                    fingerprint,
                                    expires,
                                };
                            }
                            Err(error) => break Response::Error(format!("{error}")),
                        };
                    match response.status {
                        gemini::protocol::StatusCode::Redirect(c) => {
                            redirects += 1;
                            if redirects > MAX_REDIRECTS {
                                break Response::Error(String::from("Too many redirects"));
                            }
                            println!("Redirect code {c} with meta {}", response.meta);
                            let target = response.meta.trim();
                            if target.is_empty() {
                                break Response::Error(String::from(
                                    "The server sent a redirect without a destination",
                                ));
                            }
                            let next = match url.join(target) {
                                Ok(r) => r,
                                Err(error) => break Response::Error(format!("{error}")),
                            };
                            if next.scheme() != "gemini" {
                                break Response::Redirect(next.to_string());
                            }
                            url = next;
                        }
                        gemini::protocol::StatusCode::Success(_) => {
                            let mime = if response.meta.starts_with("text/gemini") {
                                String::from("text/gemini")
                            } else if let Some((mime, _)) = response.meta.split_once(';') {
                                String::from(mime)
                            } else {
                                response.meta
                            };
                            let url = Some(url.to_string());
                            let content = Content {
                                url,
                                mime,
                                bytes: response.data,
                            };
                            break Response::Success(content);
                        }
                        gemini::protocol::StatusCode::Input(sensitive) => {
                            let input = Input {
                                meta: response.meta,
                                url: url.to_string(),
                                sensitive,
                            };
                            break Response::RequestInput(input);
                        }
                        gemini::protocol::StatusCode::ClientCertRequired(_) => {
                            break Response::CertificateRequired {
                                host: url.host_str().unwrap_or_default().to_string(),
                                url: url.to_string(),
                                meta: response.meta,
                                code: u8::from(response.status),
                            };
                        }
                        status => break Response::Error(gemini_error(status, &response.meta)),
                    }
                }
            },
            move |viewer, response| match response {
                Response::RequestInput(input) => {
                    let signal = if input.sensitive == 1 {
                        "request-input-sensitive"
                    } else {
                        "request-input"
                    };
                    viewer.append_history(&input.url);
                    viewer.emit_by_name::<()>(signal, &[&input.meta, &input.url]);
                }
                Response::Success(content) => {
                    viewer.process_gemini_response_success(&content, &url);
                }
                Response::Redirect(target) => {
                    viewer.fail_load(
                        &url.to_string(),
                        format!("The page redirects to {target}, outside Gemini"),
                    );
                    viewer.emit_by_name::<()>(
                        "request-cross-protocol-redirect",
                        &[&url.to_string(), &target],
                    );
                }
                Response::CertificateChanged {
                    host,
                    fingerprint,
                    expires,
                } => {
                    let estr = format!("The certificate for {host} has changed");
                    viewer.fail_load(&url.to_string(), estr);
                    viewer.emit_by_name::<()>(
                        "certificate-changed",
                        &[&host, &fingerprint, &expires, &url.to_string()],
                    );
                }
                Response::CertificateRequired {
                    host,
                    url: final_url,
                    meta,
                    code,
                } => {
                    let status = gemini::protocol::StatusCode::ClientCertRequired(code % 10);
                    viewer.fail_load(&final_url, gemini_error(status, &meta));
                    let has_cert = Url::parse(&final_url)
                        .is_ok_and(|u| viewer.client_certificate_scope(&u).is_some());
                    viewer.emit_by_name::<()>(
                        "certificate-required",
                        &[&host, &meta, &code, &has_cert, &final_url],
                    );
                }
                Response::Error(estr) => {
                    viewer.fail_load(&url.to_string(), estr);
                }
            },
        );
    }

    pub fn server_certificate(&self, url: &Url) -> Option<(String, i64)> {
        let key = format!("{}:{}", url.host_str()?, url.port().unwrap_or(1965));
        gemini::tofu::KnownHosts::load(&PathBuf::from(self.known_hosts()))
            .get(&key)
            .map(|c| (c.fingerprint.clone(), c.expires))
    }

    pub fn client_certificate_scope(&self, url: &Url) -> Option<String> {
        gemini::certificate::find(url, &PathBuf::from(self.client_certs()))
            .map(|(scope, _)| scope.to_string())
    }

    /// # Errors
    /// Returns an error if the certificate cannot be generated or written
    pub fn create_client_certificate(
        &self,
        url: &Url,
        whole_site: bool,
    ) -> Result<(), gemini::certificate::Error> {
        let scope = if whole_site {
            gemini::certificate::Scope::site(url)
        } else {
            gemini::certificate::Scope::from_url(url)
        }
        .ok_or(gemini::certificate::Error::InvalidUrl)?;
        gemini::certificate::generate(&scope, &PathBuf::from(self.client_certs())).map(|_| ())
    }

    /// # Errors
    /// Returns an error if the certificate cannot be generated or written
    pub fn replace_client_certificate(&self, url: &Url) -> Result<(), gemini::certificate::Error> {
        let dir = PathBuf::from(self.client_certs());
        let scope = match gemini::certificate::find(url, &dir) {
            Some((scope, _)) => scope,
            None => gemini::certificate::Scope::from_url(url)
                .ok_or(gemini::certificate::Error::InvalidUrl)?,
        };
        gemini::certificate::generate(&scope, &dir).map(|_| ())
    }

    /// # Errors
    /// Returns an error if the certificate file cannot be removed
    pub fn remove_client_certificate(&self, url: &Url) -> std::io::Result<()> {
        gemini::certificate::remove(url, &PathBuf::from(self.client_certs()))
    }

    /// # Errors
    /// Returns an error if the known hosts file cannot be written
    pub fn trust_certificate(
        &self,
        host: &str,
        fingerprint: &str,
        expires: i64,
    ) -> std::io::Result<()> {
        let cert = gemini::tofu::Certificate {
            fingerprint: fingerprint.to_string(),
            expires,
        };
        gemini::tofu::KnownHosts::load(&PathBuf::from(self.known_hosts())).trust(host, &cert)
    }

    fn spawn_request(
        &self,
        request: impl FnOnce() -> Response + Send + 'static,
        handle: impl FnOnce(&Self, Response) + 'static,
    ) {
        let viewer = self.clone();
        glib::spawn_future_local(async move {
            let response = gtk::gio::spawn_blocking(request)
                .await
                .expect("request task panicked");
            handle(&viewer, response);
        });
    }

    fn process_gemini_response_success(&self, content: &Content, url: &Url) {
        self.set_buffer_mime(&content.mime);
        self.set_buffer_content(&content.bytes);
        let end_url = content.url.as_ref().unwrap();
        match content.mime.as_str() {
            "text/gemini" => {
                self.append_history(end_url);
                self.render_gmi(&String::from_utf8_lossy(&content.bytes));
                self.emit_by_name::<()>("page-loaded", &[end_url]);
            }
            s if s.starts_with("text/") => {
                self.append_history(end_url);
                self.render_text(&String::from_utf8_lossy(&content.bytes));
                self.emit_by_name::<()>("page-loaded", &[end_url]);
            }
            s if s.starts_with("image") => {
                self.append_history(end_url);
                self.render_image_from_bytes(&content.bytes);
                self.emit_by_name::<()>("page-loaded", &[end_url]);
            }
            _ => {
                let derived = tree_magic_mini::from_u8(&content.bytes);
                if derived.starts_with("text") {
                    self.append_history(end_url);
                    self.render_text(&String::from_utf8_lossy(&content.bytes));
                    self.emit_by_name::<()>("page-loaded", &[end_url]);
                } else if derived.starts_with("image") {
                    self.append_history(end_url);
                    self.render_image_from_bytes(&content.bytes);
                    self.emit_by_name::<()>("page-loaded", &[end_url]);
                } else {
                    let filename = if let Some(segments) = url.path_segments() {
                        segments.last().unwrap_or("download")
                    } else {
                        "download"
                    }
                    .to_string();
                    self.emit_by_name::<()>("request-download", &[&content.mime, &filename]);
                }
            }
        }
    }

    /// Reloads the current page
    pub fn reload(&self) {
        self.load(&self.uri());
    }

    /// Connects to the "page-load-started" signal, emitted when the browser
    /// begins loading a uri
    pub fn connect_page_load_started<F: Fn(&Self, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("page-load-started", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let uri = values[1].get::<String>().unwrap();
            f(&obj, uri);
            None
        })
    }

    /// Connects to the "page-load-redirect" signal, emitted during a page load
    /// whenever the browser encounters a redirect
    pub fn connect_page_load_redirect<F: Fn(&Self, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("page-load-redirect", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let uri = values[1].get::<String>().unwrap();
            f(&obj, uri);
            None
        })
    }

    /// Connects to the "page-load-failed" signal, emitted whenever a page has
    /// failed to load
    pub fn connect_page_load_failed<F: Fn(&Self, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("page-load-failed", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let uri = values[1].get::<String>().unwrap();
            f(&obj, uri);
            None
        })
    }

    /// Connects to the "page-loaded" signal, emitted when the browser has
    /// successfully loaded a page
    pub fn connect_page_loaded<F: Fn(&Self, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("page-loaded", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let uri = values[1].get::<String>().unwrap();
            f(&obj, uri);
            None
        })
    }

    /// Connects to the "request-unsupported-scheme" signal, emitted when the
    /// browser has had a request to load a page with an unsupported scheme
    pub fn connect_request_unsupported_scheme<F: Fn(&Self, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("request-unsupported-scheme", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let uri = values[1].get::<String>().unwrap();
            f(&obj, uri);
            None
        })
    }

    /// Connects to the "request-download" signal, emitter when the browser has
    /// encountered a request for a file type it does not know how to render
    pub fn connect_request_download<F: Fn(&Self, String, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local(
            "request-download",
            true,
            move |values| -> Option<glib::Value> {
                let obj = values[0].get::<Self>().unwrap();
                let mime = values[1].get::<String>().unwrap();
                let filename = values[2].get::<String>().unwrap();
                f(&obj, mime, filename);
                None
            },
        )
    }

    /// Connects to the "request-new-tab" signal, emitted when the "Open in new
    /// tab" item is chosen from the context menu for link items.
    pub fn connect_request_new_tab<F: Fn(&Self, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("request-new-tab", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let uri = values[1].get::<String>().unwrap();
            f(&obj, uri);
            None
        })
    }

    /// Connects to the "request-new-window" signal, emitted when the "Open in
    /// new window" item is chosen from the context menu for link items.
    pub fn connect_request_new_window<F: Fn(&Self, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("request-new-window", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let uri = values[1].get::<String>().unwrap();
            f(&obj, uri);
            None
        })
    }

    /// Connects to the "request-input" signal, emitted when the server has
    /// requested input. The signal handler should repeat the page request with
    /// the user input appended.
    pub fn connect_request_input<F: Fn(&Self, String, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("request-input", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let meta = values[1].get::<String>().unwrap();
            let url = values[2].get::<String>().unwrap();
            f(&obj, meta, url);
            None
        })
    }

    /// Connects to the "request-input-sensitive" signal, emitted when the server
    /// has requested sensitive input. The signal handler should repeat the page
    /// request with the user input appended.
    pub fn connect_request_input_sensitive<F: Fn(&Self, String, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("request-input-sensitive", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let meta = values[1].get::<String>().unwrap();
            let url = values[2].get::<String>().unwrap();
            f(&obj, meta, url);
            None
        })
    }

    /// Connects to the "request-upload" signal, emitted when clicking on a
    /// Spartan protocol Prompt link
    pub fn connect_request_upload<F: Fn(&Self, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("request-upload", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let uri = values[1].get::<String>().unwrap();
            f(&obj, uri);
            None
        })
    }

    /// Connects to the signal emitted when a Titan URL is visited and requires
    /// the user to choose content to upload.
    pub fn connect_request_titan_upload<F: Fn(&Self, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("request-titan-upload", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let uri = values[1].get::<String>().unwrap();
            f(&obj, uri);
            None
        })
    }

    pub fn connect_certificate_changed<F: Fn(&Self, String, String, i64, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("certificate-changed", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let host = values[1].get::<String>().unwrap();
            let fingerprint = values[2].get::<String>().unwrap();
            let expires = values[3].get::<i64>().unwrap();
            let url = values[4].get::<String>().unwrap();
            f(&obj, host, fingerprint, expires, url);
            None
        })
    }

    pub fn connect_request_cross_protocol_redirect<F: Fn(&Self, String, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("request-cross-protocol-redirect", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let from = values[1].get::<String>().unwrap();
            let to = values[2].get::<String>().unwrap();
            f(&obj, from, to);
            None
        })
    }

    pub fn connect_certificate_required<
        F: Fn(&Self, String, String, u8, bool, String) + 'static,
    >(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("certificate-required", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let host = values[1].get::<String>().unwrap();
            let meta = values[2].get::<String>().unwrap();
            let code = values[3].get::<u8>().unwrap();
            let has_cert = values[4].get::<bool>().unwrap();
            let url = values[5].get::<String>().unwrap();
            f(&obj, host, meta, code, has_cert, url);
            None
        })
    }

    fn wrap_text(&self, text: &str, font_size: i32) -> String {
        let mut factor = font_size / 1525;
        if factor == 0 {
            factor = 1;
        }
        let width: usize = match gtk::prelude::WidgetExt::root(self) {
            Some(win) => std::cmp::min((win.width() / factor).try_into().unwrap(), 175),
            None => 175,
        };
        fill(glib::markup_escape_text(text).as_str(), width)
    }
}

fn gemini_error(status: gemini::protocol::StatusCode, meta: &str) -> String {
    let code = u8::from(status);
    let title = match code {
        41 => "Server unavailable",
        42 => "CGI error",
        43 => "Proxy error",
        44 => "Slow down",
        51 => "Not found",
        52 => "Gone",
        53 => "Proxy request refused",
        59 => "Bad request",
        61 => "Certificate not authorized",
        62 => "Certificate not valid",
        40..=49 => "Temporary failure",
        50..=59 => "Permanent failure",
        60..=69 => "Client certificate required",
        _ => "Unexpected response",
    };
    let meta = meta.trim();
    if code == 44 && !meta.is_empty() {
        format!("{title} ({code})\n\n> Wait {meta} seconds before trying again.")
    } else if meta.is_empty() {
        format!("{title} ({code})")
    } else {
        format!("{title} ({code})\n\n> {meta}")
    }
}
