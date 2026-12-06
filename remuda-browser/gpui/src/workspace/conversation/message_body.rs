use crate::document::browser::{Browser, ReadInlineImage};
use crate::theme::theme;
use gpui::{
    div, prelude::*, px, rgb, AnyElement, App, Context, ImageSource, RenderImage, SharedString,
    Task, WeakEntity, Window,
};
use gpui_kit::base::{SelectableText, TextView, TextViewStyle};
use remuda::document::web::{conversation_html, MarkdownHtml};
use remuda::terminal::links::Target;
use std::{
    collections::{hash_map::DefaultHasher, HashMap},
    hash::{Hash, Hasher},
    sync::Arc,
};

type InlineImages = Arc<HashMap<String, Arc<RenderImage>>>;

#[derive(IntoElement)]
pub(super) struct MessageBody {
    pub key: String,
    pub text: String,
    pub reader: Option<WeakEntity<Browser>>,
}

struct Preview {
    html: SharedString,
    formatted: bool,
    images: InlineImages,
    _load: Option<Task<()>>,
}

impl Preview {
    fn new(
        text: &str,
        reader: Option<ReadInlineImage>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let MarkdownHtml {
            body,
            formatted,
            images,
        } = conversation_html(text);
        let load = reader.filter(|_| !images.is_empty()).map(|read| {
            cx.on_release_in(window, |preview, window, _| {
                for image in preview.images.values() {
                    let _ = window.drop_image(image.clone());
                }
            })
            .detach();
            let task = cx.background_executor().spawn(async move {
                images
                    .into_iter()
                    .filter_map(|uri| read(&uri).map(|image| (uri, image)))
                    .collect::<HashMap<_, _>>()
            });
            cx.spawn(async move |view, cx| {
                let images = Arc::new(task.await);
                let _ = view.update(cx, |view, cx| {
                    view.images = images;
                    cx.notify();
                });
            })
        });
        Self {
            html: body.into(),
            formatted,
            images: Arc::default(),
            _load: load,
        }
    }
}

impl RenderOnce for MessageBody {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut version = DefaultHasher::new();
        self.text.hash(&mut version);
        self.reader.hash(&mut version);
        let key = SharedString::from(format!(
            "conversation-markup-{}-{}",
            self.key,
            version.finish()
        ));
        let read = self.reader.as_ref().and_then(|reader| {
            reader
                .upgrade()
                .and_then(|reader| reader.read(cx).inline_image_reader())
        });
        let preview = window.use_keyed_state(key.clone(), cx, |window, cx| {
            Preview::new(&self.text, read, window, cx)
        });
        let preview = preview.read(cx);
        let has_reader = self.reader.is_some();
        let drive_links = has_reader
            .then(|| remuda::document::links::in_message(&self.text))
            .unwrap_or_default();
        let content = div()
            .id(key.clone())
            .flex()
            .flex_col()
            .min_w_0()
            .gap_1()
            .text_sm()
            .line_height(px(22.))
            .whitespace_normal()
            .text_left();
        let content = if preview.formatted {
            content
                .debug_selector(|| "conversation-markdown-body".into())
                .child(rich_text(
                    key,
                    preview.html.clone(),
                    preview.images.clone(),
                    self.reader.clone(),
                    cx,
                ))
        } else {
            crate::widgets::selectable_text_region(content)
                .debug_selector(|| "conversation-plain-body".into())
                .child(SelectableText::new(key, self.text))
        };
        let links = drive_links.into_iter().filter(|uri| {
            !preview
                .html
                .contains(&format!("href=\"{}\"", uri.replace('&', "&amp;")))
        });
        content.when_some(self.reader, |body, reader| {
            body.child(drive_link_buttons(links, reader))
        })
    }
}

fn rich_text(
    key: SharedString,
    markup: SharedString,
    images: InlineImages,
    reader: Option<WeakEntity<Browser>>,
    cx: &App,
) -> TextView {
    let has_reader = reader.is_some();
    let style = TextViewStyle::from_theme(&gpui_kit::base::Theme::global(cx))
        .with_link(rgb(theme().link).into());
    TextView::html(key, markup)
        .style(style)
        .link(move |link, _| match Target::parse(link.url.as_ref()) {
            Some(Target::Drive(_)) if has_reader => Some(link.clone()),
            Some(Target::Web(_)) => Some(link.clone()),
            _ => None,
        })
        .on_link_click(move |url, _, window, cx| {
            cx.stop_propagation();
            match Target::parse(url) {
                Some(Target::Drive(_)) => {
                    if let Some(reader) = &reader {
                        open_drive(reader, url, window, cx);
                    }
                }
                Some(Target::Web(url)) => cx.open_url(url.as_str()),
                _ => {}
            }
        })
        .image_source(move |uri| {
            images.get(uri.as_ref()).cloned().map_or_else(
                || ImageSource::from(|_: &mut Window, _: &mut App| None),
                ImageSource::from,
            )
        })
}

fn drive_link_buttons(
    uris: impl Iterator<Item = String>,
    reader: WeakEntity<Browser>,
) -> AnyElement {
    div()
        .flex()
        .flex_wrap()
        .gap_2()
        .children(uris.enumerate().map(|(index, uri)| {
            let name = uri.rsplit('/').next().unwrap_or_default();
            let reader = reader.clone();
            super::action_button(
                format!("conversation-document-{index}"),
                name.to_owned(),
                false,
            )
            .accessibility_label(format!("Open {name}"))
            .text_color(rgb(theme().link))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                open_drive(&reader, &uri, window, cx);
            })
        }))
        .into_any_element()
}

fn open_drive(reader: &WeakEntity<Browser>, uri: &str, window: &mut Window, cx: &mut App) {
    let _ = reader.update(cx, |reader, cx| {
        window.dismiss_virtual_keyboard();
        reader.open_drive_link(uri);
        cx.notify();
    });
}

#[cfg(test)]
#[gpui::test]
fn conversation_links_use_the_theme_color_and_web_urls_open(cx: &mut gpui::TestAppContext) {
    use crate::theme::{self, Preference};

    struct TestView(gpui::Entity<Browser>);
    impl Render for TestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(400.))
                .child(gpui_kit::base::TextSelectionLayer)
                .child(MessageBody {
                    key: "web-link".into(),
                    text: "https://example.org/guide\n\n[Drive](remuda:///guide.md)".into(),
                    reader: Some(self.0.downgrade()),
                })
        }
    }
    cx.update(crate::widgets::init_kit);
    let (_, cx) = cx.add_window_view(|_, cx| {
        let focus = cx.focus_handle();
        TestView(cx.new(|cx| Browser::local(None, focus, cx)))
    });
    let preference = theme::preference();
    for choice in [Preference::Dark, Preference::Light] {
        theme::set_preference(choice);
        let link_color: gpui::Hsla = rgb(theme().link).into();
        let underlines = cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
            window.painted_underlines()
        });
        assert_eq!(underlines.len(), 2);
        assert!(underlines
            .iter()
            .all(|underline| underline.color == link_color.opacity(0.4)));
    }
    theme::set_preference(preference);
    let bounds = cx.debug_bounds("conversation-markdown-body").unwrap();
    let position = gpui::point(bounds.left() + px(10.), bounds.top() + px(10.));
    cx.simulate_click(position, gpui::Modifiers::none());
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://example.org/guide")
    );
}

#[cfg(test)]
#[gpui::test]
fn previews_read_only_explicit_drive_images(cx: &mut gpui::TestAppContext) {
    use std::sync::Mutex;

    struct TestView(gpui::Entity<Preview>);
    impl Render for TestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    let requests = Arc::new(Mutex::new(Vec::new()));
    let read: ReadInlineImage = Arc::new({
        let requests = requests.clone();
        move |uri| {
            requests.lock().unwrap().push(uri.to_owned());
            let frame = image::Frame::new(image::RgbaImage::new(1, 1));
            Some(Arc::new(RenderImage::new(smallvec::smallvec![frame])))
        }
    });
    let (view, cx) = cx.add_window_view(|window, cx| {
        TestView(cx.new(|cx| {
            Preview::new(
                "![Drive](remuda:///preview.png) ![Duplicate](remuda:///preview.png) \
                 ![Local](file:///private.png) ![External](https://example.org/pixel.png)",
                Some(read),
                window,
                cx,
            )
        }))
    });
    cx.run_until_parked();
    view.read_with(cx, |view, cx| {
        assert!(view.0.read(cx).images.contains_key("remuda:///preview.png"));
        assert_eq!(*requests.lock().unwrap(), ["remuda:///preview.png"]);
    });
}
