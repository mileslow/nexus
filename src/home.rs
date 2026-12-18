//! The home view: pick a folder or a remembered workspace to enter, or a
//! machine to reach over SSH.

use std::path::Path;

use gpui::{
    div, img, prelude::*, AnyElement, App, Context, Entity, FocusHandle, Focusable,
    FontWeight, PathPromptOptions, ScrollHandle, SharedString, Window, WindowControlArea,
};

use crate::app_state::{HostRecord, Place, SavedLayout, Store, WorkspaceRecord};
use crate::assets::{icon, logo};
use crate::chrome::{self, AppMenu};
use crate::platform::{home_dir, keys};
use crate::scale::{self, px};
use crate::sessions::{format_age, now_secs};
use crate::ssh::{self, ConfigHost, SshTarget};
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme;
use crate::theme_picker::ThemePicker;
use crate::update::UpdateBadge;
use crate::windows;
use crate::workspace::OpenFolder;

pub struct Home {
    search: Entity<TextInput>,
    theme_picker: Entity<ThemePicker>,
    update_badge: Entity<UpdateBadge>,
    app_menu: Entity<AppMenu>,
    /// The row the arrow keys are on, counting the workspaces and then the
    /// machines.
    highlighted: usize,
    /// The hosts named in the SSH configuration, read again each time the
    /// window comes forward.
    config_hosts: Vec<ConfigHost>,
    scroll: ScrollHandle,
    /// Which way the highlight last moved, until the row it reached has
    /// been scrolled into view.
    reveal: Option<isize>,
}

/// A machine the home view offers to connect to.
#[derive(Clone, Debug, PartialEq)]
pub struct HostRow {
    pub target: SshTarget,
    /// Where its name leads, when the SSH configuration says.
    pub address: Option<String>,
    /// When it last had a window and how that was laid out, if it has.
    pub record: Option<HostRecord>,
    /// Whether it is what was typed, rather than a machine listed already.
    pub typed: bool,
}

/// What one row of the list shows, and what picking it opens.
struct Row {
    glyph: &'static str,
    name: SharedString,
    /// Where it is: a folder's path, a machine's address.
    place_text: SharedString,
    details: SharedString,
    place: Place,
    /// A folder that has gone cannot be entered.
    available: bool,
    /// Whether it is remembered, and so can be forgotten.
    remembered: bool,
}

impl Focusable for Home {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }
}

/// Abbreviates the home directory as `~`.
pub fn display_path(path: &Path) -> String {
    if let Some(home) = home_dir() {
        if let Ok(rest) = path.strip_prefix(&home) {
            return if rest.as_os_str().is_empty() {
                "~".to_string()
            } else {
                format!("~{}{}", std::path::MAIN_SEPARATOR, rest.to_string_lossy())
            };
        }
    }
    path.to_string_lossy().into_owned()
}

/// Keeps the workspaces whose name or path contains every search term.
pub fn filter_workspaces(records: Vec<WorkspaceRecord>, query: &str) -> Vec<WorkspaceRecord> {
    let query = query.to_lowercase();
    let terms: Vec<&str> = query.split_whitespace().collect();
    records
        .into_iter()
        .filter(|record| {
            let haystack = record.root.to_string_lossy().to_lowercase();
            terms.iter().all(|term| haystack.contains(term))
        })
        .collect()
}

/// The machines to list for what is typed: those that have had a window
/// (`recent`, newest first), then the others in the SSH configuration, each
/// kept if its command or address contains every search term. Last comes
/// what was typed itself, when that names a machine not listed: always when
/// it can only be meant as one, and otherwise only when it could be a
/// machine's name and there is `nothing_else` for it to have found.
pub fn host_rows(
    recent: Vec<HostRecord>,
    config: &[ConfigHost],
    query: &str,
    nothing_else: bool,
) -> Vec<HostRow> {
    let address_of = |target: &SshTarget| {
        config
            .iter()
            .find(|host| target.is_bare() && host.name == target.destination())
            .and_then(ConfigHost::address)
    };
    let mut rows: Vec<HostRow> = recent
        .into_iter()
        .map(|record| HostRow {
            target: record.target.clone(),
            address: address_of(&record.target),
            record: Some(record),
            typed: false,
        })
        .collect();
    for host in config {
        let Some(target) = SshTarget::host(&host.name) else {
            continue;
        };
        if !rows.iter().any(|row| row.target == target) {
            rows.push(HostRow {
                target,
                address: host.address(),
                record: None,
                typed: false,
            });
        }
    }

    let lowered = query.to_lowercase();
    let terms: Vec<&str> = lowered.split_whitespace().collect();
    rows.retain(|row| {
        let mut haystack = row.target.command().to_lowercase();
        if let Some(address) = &row.address {
            haystack.push(' ');
            haystack.push_str(&address.to_lowercase());
        }
        terms.iter().all(|term| haystack.contains(term))
    });

    let meant = ssh::names_a_machine(query)
        || (nothing_else && rows.is_empty() && ssh::looks_like_a_host(query));
    if let Some(target) = SshTarget::parse(query).filter(|_| meant) {
        if !rows.iter().any(|row| row.target == target) {
            rows.push(HostRow {
                target,
                address: None,
                record: None,
                typed: true,
            });
        }
    }
    rows
}

/// "2 terminals · 1 file", or nothing when no layout is remembered.
pub fn layout_summary(layout: Option<&SavedLayout>) -> Option<String> {
    let (terminals, files) = layout?.counts();
    let plural = |count: usize, noun: &str| match count {
        1 => format!("1 {noun}"),
        count => format!("{count} {noun}s"),
    };
    let mut parts = Vec::new();
    if terminals > 0 {
        parts.push(plural(terminals, "terminal"));
    }
    if files > 0 {
        parts.push(plural(files, "file"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

impl Home {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| {
            TextInput::new("Search workspaces and SSH hosts, or type user@host", cx)
        });
        cx.subscribe_in(
            &search,
            window,
            |this, _, event: &TextInputEvent, window, cx| match event {
                TextInputEvent::Changed => {
                    this.highlighted = 0;
                    // What was found is read from the top.
                    this.reveal = Some(-1);
                    cx.notify();
                }
                TextInputEvent::Submit => {
                    let (folders, hosts) = this.entries(cx);
                    let place = match folders.get(this.highlighted) {
                        Some(record) => Some(Place::Folder(record.root.clone())),
                        None => hosts
                            .get(this.highlighted - folders.len())
                            .map(|host| Place::Ssh(host.target.clone())),
                    };
                    if let Some(place) = place {
                        this.enter(place, window, cx);
                    }
                }
                TextInputEvent::Cancel => this.search.update(cx, |search, cx| search.clear(cx)),
                TextInputEvent::MoveDown => this.move_highlight(1, cx),
                TextInputEvent::MoveUp => this.move_highlight(-1, cx),
            },
        )
        .detach();
        // Another window opening or closing a workspace changes this list.
        cx.observe_global::<Store>(|_, cx| cx.notify()).detach();
        // The SSH configuration may have been edited while the window was
        // behind another.
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.config_hosts = ssh::config_hosts();
                cx.notify();
            }
        })
        .detach();

        window.set_window_title("Nexus");
        window.focus(&search.focus_handle(cx));
        Self {
            search,
            theme_picker: cx.new(|_| ThemePicker::new()),
            update_badge: cx.new(UpdateBadge::new),
            app_menu: cx.new(|_| AppMenu::new()),
            highlighted: 0,
            config_hosts: ssh::config_hosts(),
            scroll: ScrollHandle::new(),
            reveal: None,
        }
    }

    /// What the list shows for what is typed: the workspaces, then the
    /// machines.
    fn entries(&self, cx: &App) -> (Vec<WorkspaceRecord>, Vec<HostRow>) {
        let store = cx.global::<Store>();
        let query = self.search.read(cx).text();
        let folders = filter_workspaces(store.recent(), query);
        let hosts = host_rows(
            store.recent_hosts(),
            &self.config_hosts,
            query,
            folders.is_empty(),
        );
        (folders, hosts)
    }

    fn move_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let (folders, hosts) = self.entries(cx);
        let count = (folders.len() + hosts.len()) as isize;
        if count > 0 {
            self.highlighted = (self.highlighted as isize + delta).clamp(0, count - 1) as usize;
            self.reveal = Some(delta);
            cx.notify();
        }
    }

    fn enter(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(&place, Place::Folder(root) if !root.is_dir()) {
            return;
        }
        // Replacing the window's root drops this view, so do it after the
        // current update finishes.
        window.defer(cx, move |window, cx| windows::enter(place, window, cx));
    }

    fn open_folder(&mut self, _: &OpenFolder, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.enter(Place::Folder(path), window, cx)
                    });
                }
            }
        })
        .detach();
    }

    /// How long ago something was opened, as the rows say it.
    fn opened_ago(last_opened: u64, now: u64) -> Option<String> {
        (last_opened > 0).then(|| match format_age(last_opened, now).as_str() {
            "now" => "just now".to_string(),
            age => format!("{age} ago"),
        })
    }

    fn folder_row(record: &WorkspaceRecord, now: u64, cx: &App) -> Row {
        let place = Place::Folder(record.root.clone());
        let available = record.root.is_dir();
        let mut details = Vec::new();
        if !available {
            details.push("folder missing".to_string());
        } else if cx.global::<Store>().window_for(&place).is_some() {
            details.push("open".to_string());
        }
        details.extend(layout_summary(record.layout.as_ref()));
        details.extend(Self::opened_ago(record.last_opened, now));
        Row {
            glyph: "folder",
            name: record.name().into(),
            place_text: display_path(&record.root).into(),
            details: details.join(" · ").into(),
            place,
            available,
            remembered: true,
        }
    }

    fn host_row(host: &HostRow, now: u64, cx: &App) -> Row {
        let place = Place::Ssh(host.target.clone());
        let mut details = Vec::new();
        if cx.global::<Store>().window_for(&place).is_some() {
            details.push("open".to_string());
        }
        if let Some(record) = &host.record {
            details.extend(layout_summary(record.layout.as_ref()));
            details.extend(Self::opened_ago(record.last_opened, now));
        }
        if host.typed {
            details.push("connect".to_string());
        }
        Row {
            glyph: "server",
            name: host.target.destination().to_string().into(),
            // Where the name leads, or failing that what will be run.
            place_text: host
                .address
                .clone()
                .unwrap_or_else(|| host.target.command())
                .into(),
            details: details.join(" · ").into(),
            place,
            available: true,
            remembered: host.record.is_some(),
        }
    }

    fn render_row(&self, index: usize, row: Row, cx: &mut Context<Self>) -> AnyElement {
        let Row {
            glyph,
            name,
            place_text: path,
            details,
            place,
            available: exists,
            remembered,
        } = row;
        let forget_place = place.clone();

        div()
            .id(("workspace", index))
            .group("workspace-row")
            .h(px(52.))
            .flex_none()
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(12.))
            .rounded(px(8.))
            .cursor_pointer()
            .when(index == self.highlighted, |row| row.bg(theme::bg_hover()))
            .hover(|style| style.bg(theme::bg_hover()))
            .child(icon(
                glyph,
                px(16.),
                if exists {
                    theme::accent()
                } else {
                    theme::text_faint()
                },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.5))
                            .text_color(if exists {
                                theme::text()
                            } else {
                                theme::text_faint()
                            })
                            .child(name),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(theme::text_faint())
                            .child(path),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(11.5))
                    .text_color(theme::text_muted())
                    .child(details),
            )
            .child(
                div()
                    .id(("forget", index))
                    .size(px(20.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .invisible()
                    // Only what is remembered can be forgotten.
                    .when(remembered, |forget| {
                        forget
                            .group_hover("workspace-row", |style| style.visible())
                            .hover(|style| style.bg(theme::bg_active()))
                            .child(icon("close", px(11.), theme::text_muted()))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.stop_propagation();
                                cx.update_global::<Store, _>(|store, _| {
                                    store.forget(&forget_place)
                                });
                            }))
                    }),
            )
            .on_click(
                cx.listener(move |this, _, window, cx| this.enter(place.clone(), window, cx)),
            )
            .into_any_element()
    }
}

impl Render for Home {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        scale::apply(window);
        let now = now_secs();
        let (folders, hosts) = self.entries(cx);
        let count = folders.len() + hosts.len();
        self.highlighted = self.highlighted.min(count.saturating_sub(1));
        let searching = !self.search.read(cx).text().trim().is_empty();
        let message = |text: &'static str| {
            div()
                .flex_none()
                .p(px(12.))
                .text_color(theme::text_faint())
                .child(text)
                .into_any_element()
        };

        // The workspaces, then the machines under a heading of their own.
        let mut rows: Vec<AnyElement> = Vec::with_capacity(count + 2);
        // Where in `rows` the highlighted row is, to scroll to, and what
        // heads it when it is the first row of the list or of the machines.
        let mut highlighted_at = None;
        let mut heading_at = None;
        if self.highlighted == 0 {
            heading_at = Some(0);
        }
        if folders.is_empty() && !searching {
            rows.push(message("No workspaces yet. Open a folder to start one."));
        }
        for (index, record) in folders.iter().enumerate() {
            if index == self.highlighted {
                highlighted_at = Some(rows.len());
            }
            rows.push(self.render_row(index, Self::folder_row(record, now, cx), cx));
        }
        if !hosts.is_empty() {
            rows.push(
                div()
                    .flex_none()
                    .px(px(12.))
                    .pt(px(14.))
                    .pb(px(4.))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_muted())
                    .child("SSH")
                    .into_any_element(),
            );
            if self.highlighted == folders.len() && heading_at.is_none() {
                heading_at = Some(rows.len() - 1);
            }
        }
        for (index, host) in hosts.iter().enumerate() {
            let index = folders.len() + index;
            if index == self.highlighted {
                highlighted_at = Some(rows.len());
            }
            rows.push(self.render_row(index, Self::host_row(host, now, cx), cx));
        }
        if count == 0 && searching {
            rows.push(message("No matching workspaces or SSH hosts"));
        }
        if let Some(delta) = self.reveal.take() {
            // Coming up to a row brings its heading into view with it.
            let target = if delta < 0 {
                heading_at.or(highlighted_at)
            } else {
                highlighted_at
            };
            if let Some(row) = target {
                self.scroll.scroll_to_item(row);
            }
        }

        div()
            .id("home")
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg_app())
            .text_color(theme::text())
            .text_size(theme::ui_text_size())
            .font_family(theme::UI_FONT)
            .key_context("Home")
            .on_action(cx.listener(Self::open_folder))
            .child(
                // Title bar strip: leaves room for the traffic lights.
                div()
                    .id("home-titlebar")
                    .h(theme::titlebar_height())
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .pl(px(10.))
                    .when(!chrome::CUSTOM, |bar| bar.pr(px(10.)))
                    .on_click(|event, window, _| {
                        if event.click_count() == 2 {
                            window.titlebar_double_click();
                        }
                    })
                    // Windows moves the window by the strip, and has no
                    // menu bar or window buttons of its own here.
                    .when(chrome::CUSTOM, |bar| {
                        bar.window_control_area(WindowControlArea::Drag)
                            .child(self.app_menu.clone())
                    })
                    .child(div().flex_1())
                    .child(self.update_badge.clone())
                    .child(self.theme_picker.clone())
                    .when(chrome::CUSTOM, |bar| {
                        bar.child(chrome::caption_buttons(window))
                    }),
            )
            .child(
                div().flex_1().min_h_0().flex().justify_center().child(
                    div()
                        .w(px(640.))
                        .max_w_full()
                        .h_full()
                        .px(px(20.))
                        .pt((window.viewport_size().height * 0.08).min(px(72.)))
                        .pb(px(24.))
                        .flex()
                        .flex_col()
                        .gap(px(14.))
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(14.))
                                .child(img(logo()).size(px(56.)).flex_none())
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.))
                                        .child(
                                            div()
                                                .text_size(px(22.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child("Nexus"),
                                        )
                                        .child(
                                            div().text_color(theme::text_muted()).child(
                                                "Pick a workspace to enter, open a folder, \
                                                 or connect to a machine over SSH.",
                                            ),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .h(px(34.))
                                .px(px(10.))
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .rounded(px(8.))
                                .bg(theme::bg_input())
                                .border_1()
                                .border_color(theme::border())
                                .child(icon("search", px(14.), theme::text_faint()))
                                .child(self.search.clone()),
                        )
                        .child(
                            div()
                                .id("workspace-list")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .track_scroll(&self.scroll)
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .children(rows),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(12.))
                                .child(
                                    div()
                                        .id("open-folder")
                                        .h(px(30.))
                                        .px(px(12.))
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .rounded(px(7.))
                                        .border_1()
                                        .border_color(theme::border_strong())
                                        .cursor_pointer()
                                        .hover(|style| style.bg(theme::bg_hover()))
                                        .child(icon("folder-open", px(14.), theme::text_muted()))
                                        .child("Open Folder…")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_folder(&OpenFolder, window, cx)
                                        })),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(theme::text_faint())
                                        .child(
                                        keys(
                                            "⌘O open folder · ⌘⇧N new window · ↑↓ and Enter to pick",
                                            "Ctrl+Shift+O open folder · Ctrl+Shift+N new window · ↑↓ and Enter to pick",
                                        ),
                                    ),
                                ),
                        ),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::{SavedLayout, SavedNode, SavedTab};

    fn record(root: &str, tabs: Vec<SavedTab>) -> WorkspaceRecord {
        WorkspaceRecord {
            root: root.into(),
            last_opened: 1,
            layout: (!tabs.is_empty()).then(|| SavedLayout {
                sidebar_width: 280.,
                sidebar_visible: true,
                collapsed: [false; 3],
                files_share: 0.5,
                git_collapsed: false,
                git_share: 1. / 3.,
                tree: SavedNode::Pane { tabs, active: 0 },
                active_pane: 0,
                files: Vec::new(),
                active_file: 0,
                viewer_share: 1. / 3.,
            }),
        }
    }

    fn terminal() -> SavedTab {
        SavedTab::Terminal {
            cwd: "/x".into(),
            chat: None,
            view: None,
            model: None,
            effort: None,
            width: None,
            zoom: None,
        }
    }

    #[test]
    fn summarizes_a_remembered_layout() {
        assert_eq!(layout_summary(None), None);
        assert_eq!(layout_summary(record("/a", vec![]).layout.as_ref()), None);
        assert_eq!(
            layout_summary(record("/a", vec![terminal()]).layout.as_ref()).as_deref(),
            Some("1 terminal")
        );
        let tabs = vec![
            terminal(),
            terminal(),
            SavedTab::File {
                path: "/x/a.rs".into(),
                width: None,
                zoom: None,
            },
        ];
        assert_eq!(
            layout_summary(record("/a", tabs).layout.as_ref()).as_deref(),
            Some("2 terminals · 1 file")
        );
    }

    fn config() -> Vec<ConfigHost> {
        let host = |name: &str, user: Option<&str>, hostname: Option<&str>| ConfigHost {
            name: name.into(),
            user: user.map(str::to_owned),
            hostname: hostname.map(str::to_owned),
        };
        vec![
            host("render-dev", Some("ubuntu"), Some("ec2-3-140.amazonaws.com")),
            host("bastion", None, None),
            host("video-vm", Some("miles"), Some("10.128.0.7")),
        ]
    }

    fn visited(text: &str, last_opened: u64) -> HostRecord {
        HostRecord {
            target: SshTarget::parse(text).unwrap(),
            last_opened,
            layout: None,
        }
    }

    /// The rows as `destination` or `destination*` when it is what was typed.
    fn listed(rows: &[HostRow]) -> Vec<String> {
        rows.iter()
            .map(|row| format!("{}{}", row.target.destination(), if row.typed { "*" } else { "" }))
            .collect()
    }

    #[test]
    fn machines_visited_come_before_the_rest_of_the_configuration() {
        let recent = vec![visited("-p 2222 me@10.0.0.5", 9), visited("video-vm", 4)];
        let rows = host_rows(recent.clone(), &config(), "", false);
        assert_eq!(listed(&rows), ["me@10.0.0.5", "video-vm", "render-dev", "bastion"]);
        // One from the configuration is listed once, with where it leads
        // and when it was visited.
        assert_eq!(rows[1].address.as_deref(), Some("miles@10.128.0.7"));
        assert_eq!(rows[1].record, Some(recent[1].clone()));
        assert_eq!(rows[0].address, None);
        assert_eq!(rows[2].record, None);
        assert_eq!(rows[3].address, None);
        // With nothing visited and nothing configured there is nothing.
        assert!(host_rows(Vec::new(), &[], "", true).is_empty());
    }

    #[test]
    fn machines_are_searched_by_name_address_and_command() {
        let recent = vec![visited("-p 2222 me@10.0.0.5", 9)];
        let find = |query: &str| listed(&host_rows(recent.clone(), &config(), query, false));
        assert_eq!(find("RENDER"), ["render-dev"]);
        assert_eq!(find("amazonaws ubuntu"), ["render-dev"]);
        assert_eq!(find("10."), ["me@10.0.0.5", "video-vm"]);
        assert_eq!(find("2222"), ["me@10.0.0.5"]);
        // Typing the command finds them as well as typing the name.
        assert_eq!(find("ssh bastion"), ["bastion"]);
        assert!(find("zzz yyy").is_empty());
    }

    #[test]
    fn what_is_typed_can_be_connected_to() {
        let find = |query: &str, nothing_else: bool| {
            listed(&host_rows(Vec::new(), &config(), query, nothing_else))
        };
        // A destination with its user, or a whole command, is offered
        // whatever else was found.
        assert_eq!(find("deploy@10.0.0.9", false), ["deploy@10.0.0.9*"]);
        assert_eq!(find("ssh -p 2222 deploy@10.0.0.9", false), ["deploy@10.0.0.9*"]);
        assert_eq!(find("ssh ren", false), ["render-dev", "ren*"]);
        // Not when it is a machine listed already.
        assert_eq!(find("ssh render-dev", false), ["render-dev"]);
        assert_eq!(find("bastion", true), ["bastion"]);
        // A bare word is taken as a search until nothing matches it.
        assert_eq!(find("devbox", false), Vec::<String>::new());
        assert_eq!(find("devbox", true), ["devbox*"]);
        assert_eq!(find("10.1.2.3", true), ["10.1.2.3*"]);
        assert_eq!(find("two words", true), Vec::<String>::new());
        assert_eq!(find("ssh -p 2222", true), Vec::<String>::new());
        let rows = host_rows(Vec::new(), &[], "ssh -i ~/k.pem ec2-user@box", false);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].typed && rows[0].record.is_none());
    }

    #[test]
    fn searches_names_and_paths() {
        let records = vec![
            record("/work/ansa", vec![]),
            record("/work/nexus", vec![]),
            record("/play/Ansa-site", vec![]),
        ];
        let names = |query: &str| -> Vec<String> {
            filter_workspaces(records.clone(), query)
                .iter()
                .map(|record| record.name())
                .collect()
        };
        assert_eq!(names(""), vec!["ansa", "nexus", "Ansa-site"]);
        assert_eq!(names("ANSA"), vec!["ansa", "Ansa-site"]);
        assert_eq!(names("work ans"), vec!["ansa"]);
        assert!(names("zzz").is_empty());
    }
}
