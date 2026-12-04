use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use chrono::{DateTime, Utc};
use iced::mouse;
use iced::widget::{
    button, checkbox, column, container, horizontal_rule, horizontal_space, mouse_area, pick_list, row,
    scrollable, stack, text, text_editor, text_input, vertical_rule, Space,
};
use iced::{Alignment, Color, Element, Length, Subscription, Task, Theme, Vector};

use crate::db::Database;
use crate::opml;
use crate::browser::{self, FirefoxProfile};
use crate::feed::{Discovery, FeedFetcher, FoundFeed, StoryImage};
use crate::story_content::{self, Block, LinkSpan};
use crate::context_menu::context_menu;
use crate::follow_cursor::follow_cursor;
use crate::keep_place::keep_place;
use crate::key_press::{on_key_press, scroll_by_step, scroll_into_view};
use crate::lazy_load::on_visible;
use crate::image_space::image_space;
use crate::story_text::{find_matches, story_text, TextRange};
use crate::icons::{dim_color, dim_text, icon, Icon, Tint};
use crate::spinner::spinner;
use crate::split::split;
use crate::on_escape::on_escape;
use crate::models::{Article, ArticleFilter, Feed, Folder, FeedSyncSummary, TagView};

const FOLDER_INPUT_ID: &str = "new_folder_input_id";
const RENAME_FEED_INPUT_ID: &str = "rename_feed_input_id";
const EDIT_FEED_TITLE_INPUT_ID: &str = "edit_feed_title_input_id";
const RENAME_FOLDER_INPUT_ID: &str = "rename_folder_input_id";
const ADD_FEED_URL_INPUT_ID: &str = "add_feed_url_input_id";

/// How many article cards to render at a time. Every message rebuilds and
/// re-lays out the whole widget tree, so rendering thousands of cards made each
/// update cost 100+ ms (and made drag-and-drop lag). More load on demand.
const ARTICLE_PAGE_SIZE: usize = 150;

/// How long a status message (toast) stays up before dismissing itself
const STATUS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Story images start downloading once they're within this distance of the
/// visible part of the reader (about a screen ahead)
const IMAGE_PRELOAD_MARGIN: f32 = 1000.0;

/// Memory the open story's images may use once decoded. Each can take up to
/// ~30 MB (1600x4800), and a story can hold hundreds; past this, the images
/// loaded longest ago (normally those farthest from where you're reading)
/// are released and reload if scrolled back to.
const STORY_IMAGE_MEMORY: u64 = 400 * 1024 * 1024;

/// Story images downloaded at once. Each download can hold up to 20 MB
/// until it's decoded, and a story can ask for 100+ images in one go.
const MAX_IMAGE_DOWNLOADS: usize = 4;

/// Setting: "light" for the light theme; dark otherwise (the default)
const THEME_SETTING: &str = "theme";

/// Setting: download story images as they scroll into view (default), or
/// only when clicked
const LOAD_IMAGES_SETTING: &str = "load_images";

/// Setting: closing the window keeps Shreader running in the system tray
/// (default), refreshing in the background
const KEEP_IN_TRAY_SETTING: &str = "keep_in_tray";

/// Setting: list unread stories before read ones
const UNREAD_FIRST_SETTING: &str = "unread_first";

/// Setting: show messages in the corner of the window (default), or none
const NOTIFICATIONS_SETTING: &str = "notifications";
/// The Firefox profile directory links open in; unset for the default browser
const OPEN_LINKS_SETTING: &str = "open_links_in";

/// Story list column width: default, limits, and where it's saved
const ARTICLE_LIST_DEFAULT_WIDTH: f32 = 360.0;
const ARTICLE_LIST_MIN_WIDTH: f32 = 260.0;
const READER_MIN_WIDTH: f32 = 320.0;
/// Widest the story text gets; past this, lines get too long to read comfortably
const READER_TEXT_MAX_WIDTH: f32 = 760.0;
/// Room the story's scrollbar takes on the right (default 10px bar + 4px gap).
/// The headline and footer leave the same room, so all three center alike.
const READER_SCROLLBAR_GUTTER: f32 = 14.0;
const ARTICLE_LIST_WIDTH_SETTING: &str = "article_list_width";
/// Settings key: comma-separated ids of folders the user collapsed. Collapsed
/// rather than expanded ones are stored, so new folders start out open.
const COLLAPSED_FOLDERS_SETTING: &str = "collapsed_folders";
/// Settings keys for automatic refreshing: on/off, and the interval in minutes.
const AUTO_REFRESH_SETTING: &str = "auto_refresh";
const AUTO_REFRESH_MINUTES_SETTING: &str = "auto_refresh_minutes";
/// Akregator's defaults: "Use interval fetching" on, every 30 minutes.
const DEFAULT_AUTO_REFRESH_MINUTES: u32 = 30;
/// Intervals offered in Settings, in minutes.
const AUTO_REFRESH_CHOICES: [u32; 10] = [5, 10, 15, 30, 60, 120, 240, 360, 720, 1440];

/// An automatic refresh interval, shown as "30 minutes", "2 hours"...
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshInterval(u32);

impl std::fmt::Display for RefreshInterval {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let m = self.0;
        let (n, unit) = if m % 1440 == 0 {
            (m / 1440, "day")
        } else if m % 60 == 0 {
            (m / 60, "hour")
        } else {
            (m, "minute")
        };
        write!(f, "{} {}{}", n, unit, if n == 1 { "" } else { "s" })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveFilter {
    All,
    Unread,
    Starred,
    Folder(i64),
    Feed(i64),
    /// The stories sorted into a tag (see `shreader_tags`)
    Tag(i64),
}

pub struct RssApp {
    db: Database,
    fetcher: Arc<FeedFetcher>,
    folders: Vec<Folder>,
    feeds: Vec<Feed>,
    articles: Vec<Article>,
    /// How many stories are loaded into `articles` (and shown)
    article_render_limit: usize,
    /// How many stories the current view has in all
    article_total: usize,
    /// What `articles` was loaded for: while it stays the same, reloads keep
    /// the stories in the order they're shown (see `load_list_page`)
    list_view: Option<ListView>,
    /// Counts changes of `list_view`, so the story list knows a new view
    /// from a reloaded one (see `keep_place`)
    list_generation: u64,
    /// The open story's list entry (no body; see `reader_body`), while it's
    /// part of the current view
    open_article: Option<Article>,
    expanded_folders: HashSet<i64>,
    active_filter: ActiveFilter,
    /// The tags in use, for the sidebar
    tag_views: Vec<TagView>,
    /// (folder, tag) for every tag a folder's stories are sorted into
    folder_tags: Vec<(i64, i64)>,
    selected_article_id: Option<i64>,
    /// The selected story split into text and images, converted once when
    /// it's opened (too slow to redo on every view rebuild)
    reader_body: Option<(i64, Vec<Block>)>,
    /// Images of the open story, by URL
    story_images: HashMap<String, ImageState>,
    /// Counts image loads, for `ImageState::Raster::order`
    image_loads: u64,
    /// Images waiting to download, in the order they were asked for
    image_queue: VecDeque<String>,
    /// Downloads in progress. Dropping a handle cancels its download.
    image_downloads: HashMap<String, iced::task::Handle>,
    /// Whether story images load automatically (`LOAD_IMAGES_SETTING`)
    load_images: bool,
    /// The Firefox profile links open in, rather than the default browser
    /// (`OPEN_LINKS_SETTING`)
    link_profile: Option<PathBuf>,
    /// Whether messages pop up in the corner (`NOTIFICATIONS_SETTING`)
    notifications: bool,
    /// The light theme instead of the dark one (`THEME_SETTING`)
    light_mode: bool,
    /// Whether the story list shows unread stories first (`UNREAD_FIRST_SETTING`)
    unread_first: bool,
    /// The main window, while it's open (it isn't while running in the tray)
    main_window: Option<iced::window::Id>,
    /// Whether the desktop shows Shreader's tray icon
    tray: bool,
    /// Whether closing the window keeps the app in the tray (`KEEP_IN_TRAY_SETTING`)
    keep_in_tray: bool,
    /// The open story's text blocks as read-only editors, so text can be
    /// selected and copied (iced's plain `text` can't be selected)
    reader_texts: Vec<text_editor::Content>,
    /// The links in each of `reader_texts`
    reader_links: Vec<std::sync::Arc<Vec<LinkSpan>>>,
    /// A link pressed in the story text: opened when the button is released,
    /// unless the press turned into a drag (selecting text)
    pressed_link: Option<String>,
    /// The link under the right click that opened the story text's menu
    menu_link: Option<String>,
    /// The find bar, while it's open
    find: Option<FindState>,
    /// Text block whose right-click (Copy / Select all) menu is open
    reader_text_menu: Option<usize>,
    search_query: String,
    new_folder_input: String,
    show_new_folder_input: bool,
    /// Refreshes (and new-feed downloads) in progress. A count, not a flag:
    /// adding a feed during a full refresh runs both at once, and the first
    /// to finish mustn't make the app think nothing is running.
    syncs_running: u32,
    status_message: Option<(String, bool)>,
    /// Bumped whenever a new status message appears; see `STATUS_TIMEOUT`
    status_generation: u64,
    stats: (i64, i64, i64), // (total_feeds, total_articles, unread_articles)
    /// Starred stories in the whole archive (for the sidebar)
    starred_total: i64,

    // Drag-and-drop state
    dragging_feed: Option<i64>,                 // feed_id being dragged
    dragging_folder: Option<i64>,               // folder_id being dragged
    /// Refresh all feeds every `auto_refresh_minutes` (Settings)
    auto_refresh: bool,
    auto_refresh_minutes: u32,

    // Feed context menu (right click) and in-place rename
    feed_menu: Option<FeedMenu>,
    renaming_feed: Option<(i64, String)>,       // (feed_id, edited title)
    editing_feed: Option<EditFeedDialog>,

    add_feed: Option<AddFeedDialog>,
    /// The Settings window, while open
    settings: Option<SettingsState>,
    /// Story whose right-click menu is open
    article_menu: Option<i64>,
    article_list_width: f32,

    // Folder context menu (right click) and in-place rename
    folder_menu: Option<FolderMenu>,
    tag_menu: Option<TagMenu>,
    renaming_folder: Option<(i64, String)>,     // (folder_id, edited name)
    drag_hover_target: Option<DropTarget>,
}

/// What a dragged feed is currently over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropTarget {
    /// A folder header (None = the Uncategorized header): move to the end of it
    Folder(Option<i64>),
    /// Another feed row: take that feed's position (reorders within a folder,
    /// or moves into that feed's folder at that spot)
    Feed(i64),
}

/// The open right-click menu for a feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FeedMenu {
    feed_id: i64,
    page: FeedMenuPage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FeedMenuPage {
    Main,
    /// Folder list for "Move to…"
    MoveTo,
    /// The "are you sure?" step for Delete
    ConfirmDelete,
}

/// The open right-click menu for a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FolderMenu {
    folder_id: i64,
    /// Showing the "are you sure?" step for Delete
    confirm_delete: bool,
}

/// The open right-click menu for a tag in the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TagMenu {
    tag_id: i64,
    /// Asking how to delete it: how many answers the user has given about it
    confirm_delete: Option<i64>,
}

/// State of the "Edit feed" dialog.
#[derive(Debug, Clone)]
struct EditFeedDialog {
    feed_id: i64,
    title: String,
    url: String,
    error: Option<String>,
}

/// Download state of an image in the open story.
#[derive(Debug, Clone)]
enum ImageState {
    Loading,
    /// Photos, and SVGs drawn into pixels in the background. `order` says
    /// when it loaded, so the oldest are released first.
    Raster { handle: iced::widget::image::Handle, width: u32, height: u32, order: u64 },
    /// Released to keep memory in check (`STORY_IMAGE_MEMORY`). Its space is
    /// kept, and it loads again when scrolled near.
    Released { width: u32, height: u32 },
    /// Released, and downloading again
    Reloading { width: u32, height: u32 },
    Failed,
}

/// Find in story (Ctrl+F)
#[derive(Debug, Clone, Default)]
struct FindState {
    query: String,
    /// The matches in each of the story's text blocks
    matches: Vec<Vec<TextRange>>,
    /// Index of the current match, counting through all blocks
    current: usize,
}

impl FindState {
    fn total(&self) -> usize {
        self.matches.iter().map(Vec::len).sum()
    }

    /// The current match as (text block, index within it)
    fn current_location(&self) -> Option<(usize, usize)> {
        let mut remaining = self.current;
        for (block, matches) in self.matches.iter().enumerate() {
            if remaining < matches.len() {
                return Some((block, remaining));
            }
            remaining -= matches.len();
        }
        None
    }
}

/// Most matches found in one story (finding "e" in a long story could
/// otherwise mean tens of thousands of highlights)
const MAX_FIND_MATCHES: usize = 5000;

/// Id of the find bar's text field
const FIND_INPUT_ID: &str = "find-in-story";

/// State of the Settings window.
#[derive(Debug, Clone)]
struct SettingsState {
    /// "Keep starred stories" when clearing
    keep_starred: bool,
    /// While asking to confirm clearing: (stories to delete, starred kept)
    confirm_clear: Option<(i64, i64)>,
    /// A file chooser (import or export) is open
    choosing_file: bool,
    /// Outcome of the last import: (message, is_error)
    import_result: Option<(String, bool)>,
    /// Outcome of the last export: (message, is_error)
    export_result: Option<(String, bool)>,
    /// The Firefox profiles links can open in, read when Settings opens
    firefox_profiles: Vec<FirefoxProfile>,
}

/// State of the "Add feed" dialog.
#[derive(Debug, Clone)]
struct AddFeedDialog {
    url: String,
    name: String,
    /// The user typed their own name, so the feed's title no longer overwrites it
    name_edited: bool,
    folder: FolderChoice,
    lookup: FeedLookup,
    /// Bumped on every URL edit; lookups for older URLs are ignored
    lookup_generation: u64,
    error: Option<String>,
    /// The feeds found on the web page typed in (its address was replaced
    /// by the first one's); several are offered to choose from
    found: Vec<FoundFeed>,
}

/// Progress of fetching the typed URL to fill in the feed's name.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FeedLookup {
    Idle,
    Pending,
    /// `from_page`: found on the web page that was typed in
    Found { story_count: usize, from_page: bool },
    Failed(String),
}

/// An entry in the Add feed dialog's folder picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderChoice {
    id: Option<i64>,
    name: String,
}

impl std::fmt::Display for FolderChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)
    }
}

/// How long URL typing must pause before the feed is looked up.
const FEED_LOOKUP_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

/// Which edge of a feed row shows the insertion line while dragging over it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InsertEdge {
    Top,
    Bottom,
}

#[derive(Debug, Clone)]
pub enum Message {
    SelectFilter(ActiveFilter),
    SelectArticle(i64),
    /// Stories were sorted into tags in the background (after a refresh):
    /// how many are in one
    TagsSorted(Result<usize, String>),
    /// From the reader: a story is (`true`) or isn't in a tag
    CorrectTag(i64, i64, bool),
    /// Left/Right arrow: open the previous (`false`) or next (`true`) story
    /// in the list
    SelectAdjacentStory(bool),
    /// Up/Down arrow: scroll the open story by this many pixels
    ScrollReader(f32),
    FeedAdded(Result<(i64, String), String>),
    RefreshClicked,
    SyncFinished(Result<Vec<FeedSyncSummary>, String>),
    /// The automatic refresh timer fired
    AutoRefreshTick,
    SetAutoRefresh(bool),
    SetLoadImages(bool),
    SetLinkOpener(LinkOpener),
    SetNotifications(bool),
    SetLightMode(bool),
    ToggleUnreadFirst,
    /// With Unread first on: opens the view's oldest unread story, the last
    /// of the unread ones
    JumpToOldestUnread,
    /// The window's close button
    WindowCloseRequested,
    /// From the tray, or a second copy of the app
    Desktop(crate::desktop::Command),
    SetKeepInTray(bool),
    Quit,
    OpenFind,
    FindQueryChanged(String),
    FindNext,
    FindPrevious,
    CloseFind,
    SetAutoRefreshInterval(RefreshInterval),
    SearchChanged(String),
    ToggleStar(i64),
    ToggleRead(i64),
    DeleteFeed(i64),
    OpenUrl(String),
    /// Opening a link failed (why)
    LinkNotOpened(String),
    DismissStatus,
    /// The auto-dismiss timer for status message number `.0` ran out
    StatusTimedOut(u64),
    ShowMoreArticles,

    /// Selecting text etc. in story text block `.0` (edits are ignored)
    ReaderTextAction(usize, text_editor::Action),
    /// Right click in story text block `usize`, at this point in it
    OpenReaderTextMenu(usize, iced::Point),
    /// The left button was released over the story text
    ReaderMouseReleased,
    CopyLink(String),
    CloseReaderTextMenu,
    CopyReaderSelection(usize),
    SelectAllReaderText(usize),
    /// A story image scrolled near the visible area: download it
    LoadStoryImage(String),
    /// An image in the open story finished downloading (or failed)
    StoryImageLoaded(String, Result<StoryImage, String>),

    // Divider between the story list and the reader
    ArticleListResized(f32),
    ArticleListResizeEnded,

    // Settings window
    OpenSettings,
    CloseSettings,
    SetKeepStarred(bool),
    AskClearStories,
    CancelClearStories,
    ClearStories,
    ImportOpml,
    /// The OPML file chooser closed: `None` if cancelled, else (file name, contents)
    OpmlFilePicked(Option<Result<(String, String), String>>),
    ExportOpml,
    /// The export file chooser closed: `None` if cancelled, else the saved
    /// file's name and how many feeds it holds, or an error
    OpmlExported(Option<Result<(String, usize), String>>),
    /// Give memory freed by a closed story's images back to the system
    ReleaseMemory,

    // Add feed dialog
    OpenAddFeed,
    AddFeedUrlChanged(String),
    AddFeedNameChanged(String),
    AddFeedFolderSelected(FolderChoice),
    /// The URL stopped changing; fetch it if it's still the current one
    AddFeedLookupDue(u64),
    AddFeedLookupDone(u64, Result<Discovery, String>),
    /// One of the feeds found on the web page typed in
    AddFeedChooseFound(FoundFeed),
    SubmitAddFeed,
    CancelAddFeed,

    // Folder Actions
    ToggleFolderExpand(i64),
    ShowNewFolderInput,
    CancelNewFolderInput,
    NewFolderInputChanged(String),
    CreateFolderClicked,
    DeleteFolder(i64),
    OpenTagMenu(i64),
    CloseTagMenu,
    AskDeleteTag(i64),
    /// Deletes a tag; `keep_training`: keep the user's answers about it and
    /// its model (they come back with a tag of the same name)
    DeleteTag { tag_id: i64, keep_training: bool },
    SetTagRead(i64),
    OpenFolderMenu(i64),
    CloseFolderMenu,
    AskDeleteFolder(i64),
    StartRenameFolder(i64),
    RenameFolderInputChanged(String),
    SubmitRenameFolder,
    CancelRenameFolder,

    // Story context menu
    OpenArticleMenu(i64),
    CloseArticleMenu,
    SetArticleRead(i64, bool),
    OpenArticleInBrowser(String),

    // Read state & refresh for one feed or folder (context menus)
    SetFeedRead(i64, bool),
    SetFolderRead(i64, bool),
    RefreshFeed(i64),
    RefreshFolder(i64),
    /// A single feed / folder refresh finished; carries its display name
    PartialRefreshFinished(String, Result<Vec<FeedSyncSummary>, String>),

    // Feed context menu & rename
    OpenFeedMenu(i64),
    CloseFeedMenu,
    AskDeleteFeed(i64),
    ShowMoveToMenu(i64),
    FeedMenuBack(i64),
    MoveFeedTo(i64, Option<i64>),
    OpenEditFeed(i64),
    EditFeedTitleChanged(String),
    EditFeedUrlChanged(String),
    SaveEditFeed,
    CancelEditFeed,
    /// Does nothing; used where an event must be consumed (e.g. a modal backdrop)
    Noop,
    StartRenameFeed(i64),
    RenameFeedInputChanged(String),
    SubmitRenameFeed,
    CancelRenameFeed,
    EscapePressed,

    // Drag-and-Drop Actions
    DragFeedStarted(i64),
    DragFolderStarted(i64),
    DragOverTarget(DropTarget),
    DragLeaveTarget(DropTarget),
    DropOnTarget(DropTarget),
    DragFeedDropped,
}

impl RssApp {
    /// `tray`: whether the tray icon is showing (see `desktop::start_tray`).
    pub fn new(db: Database, tray: bool) -> (Self, Task<Message>) {
        let fetcher = Arc::new(FeedFetcher::new());

        let mut app = Self {
            db,
            fetcher,
            folders: Vec::new(),
            feeds: Vec::new(),
            articles: Vec::new(),
            article_render_limit: ARTICLE_PAGE_SIZE,
            list_view: None,
            list_generation: 0,
            article_total: 0,
            open_article: None,
            expanded_folders: HashSet::new(),
            active_filter: ActiveFilter::All,
            tag_views: Vec::new(),
            folder_tags: Vec::new(),
            selected_article_id: None,
            reader_body: None,
            story_images: HashMap::new(),
            image_loads: 0,
            image_queue: VecDeque::new(),
            image_downloads: HashMap::new(),
            load_images: true,
            link_profile: None,
            notifications: true,
            light_mode: false,
            unread_first: false,
            main_window: None,
            tray,
            keep_in_tray: true,
            reader_texts: Vec::new(),
            reader_links: Vec::new(),
            pressed_link: None,
            menu_link: None,
            find: None,
            reader_text_menu: None,
            search_query: String::new(),
            new_folder_input: String::new(),
            show_new_folder_input: false,
            syncs_running: 0,
            status_message: None,
            status_generation: 0,
            stats: (0, 0, 0),
            starred_total: 0,
            dragging_feed: None,
            dragging_folder: None,
            auto_refresh: true,
            auto_refresh_minutes: DEFAULT_AUTO_REFRESH_MINUTES,
            feed_menu: None,
            renaming_feed: None,
            editing_feed: None,
            add_feed: None,
            settings: None,
            article_menu: None,
            article_list_width: ARTICLE_LIST_DEFAULT_WIDTH,
            folder_menu: None,
            tag_menu: None,
            renaming_folder: None,
            drag_hover_target: None,
        };

        app.reload_data();

        if let Some(width) = app
            .db
            .get_setting(ARTICLE_LIST_WIDTH_SETTING)
            .ok()
            .flatten()
            .and_then(|w| w.parse::<f32>().ok())
            .filter(|w| w.is_finite())
        {
            app.article_list_width = width;
        }

        if let Ok(Some(dir)) = app.db.get_setting(OPEN_LINKS_SETTING) {
            app.link_profile = Some(PathBuf::from(dir)).filter(|d| !d.as_os_str().is_empty());
        }
        if let Ok(Some(on)) = app.db.get_setting(LOAD_IMAGES_SETTING) {
            app.load_images = on != "false";
        }
        if let Ok(Some(on)) = app.db.get_setting(NOTIFICATIONS_SETTING) {
            app.notifications = on != "false";
        }
        app.light_mode = matches!(app.db.get_setting(THEME_SETTING), Ok(Some(theme)) if theme == "light");
        app.unread_first = matches!(app.db.get_setting(UNREAD_FIRST_SETTING), Ok(Some(on)) if on == "true");
        app.keep_in_tray = !matches!(app.db.get_setting(KEEP_IN_TRAY_SETTING), Ok(Some(on)) if on == "false");
        if let Ok(Some(on)) = app.db.get_setting(AUTO_REFRESH_SETTING) {
            app.auto_refresh = on != "false";
        }
        if let Some(minutes) = app
            .db
            .get_setting(AUTO_REFRESH_MINUTES_SETTING)
            .ok()
            .flatten()
            .and_then(|m| m.parse::<u32>().ok())
            .filter(|&m| m > 0)
        {
            app.auto_refresh_minutes = minutes;
        }

        // Folders open as they were left: all expanded except those the user
        // collapsed
        let collapsed: HashSet<i64> = app
            .db
            .get_setting(COLLAPSED_FOLDERS_SETTING)
            .ok()
            .flatten()
            .map(|ids| ids.split(',').filter_map(|id| id.trim().parse().ok()).collect())
            .unwrap_or_default();
        app.expanded_folders = app
            .folders
            .iter()
            .map(|f| f.id)
            .filter(|id| !collapsed.contains(id))
            .collect();

        // Start in the top folder
        if let Some(top) = app.folders.first() {
            app.active_filter = ActiveFilter::Folder(top.id);
            app.reload_articles();
        }

        // If feeds exist, automatically trigger an initial background sync
        let initial_task = if !app.feeds.is_empty() {
            let db_clone = app.db.clone();
            let fetcher_clone = app.fetcher.clone();
            app.syncs_running += 1;
            Task::perform(
                async move {
                    fetcher_clone
                        .sync_all_feeds(&db_clone)
                        .await
                        .map_err(|e| e.to_string())
                },
                Message::SyncFinished,
            )
        } else {
            Task::none()
        };

        let open_window = app.open_main_window();
        let sort = app.sort_into_tags();
        (app, Task::batch([open_window, initial_task, sort]))
    }

    /// Opens the main window (it's closed while the app runs in the tray).
    fn open_main_window(&mut self) -> Task<Message> {
        let (id, opened) = iced::window::open(crate::desktop::main_window_settings());
        self.main_window = Some(id);
        opened.map(|_| Message::Noop)
    }

    /// The window title
    pub fn title(&self, _window: iced::window::Id) -> String {
        "Shreader RSS Reader".to_string()
    }

    pub fn subscription(&self) -> Subscription<Message> {
        // No global event listeners: they're fed every mouse move and can overflow
        // their channel ("TrySendError { kind: Full }"). Drag release comes from
        // the floating badge (follow_cursor.rs); Esc for context menus from the
        // menu overlay (context_menu.rs), and for the rename fields and dialogs
        // from `on_escape` wrappers.
        //
        // The refresh timer is fine: it ticks once per interval. Changing the
        // interval makes a new subscription, which restarts the countdown.
        //
        // The tray and a second copy of the app send their requests through
        // `desktop::commands`.
        let refresh = if self.auto_refresh && self.auto_refresh_minutes > 0 {
            iced::time::every(std::time::Duration::from_secs(u64::from(self.auto_refresh_minutes) * 60))
                .map(|_| Message::AutoRefreshTick)
        } else {
            Subscription::none()
        };
        let desktop = Subscription::run(crate::desktop::commands).map(Message::Desktop);
        Subscription::batch([refresh, desktop])
    }

    fn reload_data(&mut self) {
        self.tag_views = self.db.tag_views().unwrap_or_default();
        self.folder_tags = self.db.with_conn(|c| shreader_tags::store::folder_tags(c)).unwrap_or_default();
        if let ActiveFilter::Tag(tag) = self.active_filter {
            // Deleted in the trainer, or no longer used by any folder
            if !self.tag_views.iter().any(|t| t.id == tag) {
                self.active_filter = ActiveFilter::All;
            }
        }
        self.folders = self.db.get_folders().unwrap_or_default();
        self.feeds = self.db.get_feeds().unwrap_or_default();
        self.stats = self.db.get_total_stats().unwrap_or((0, 0, 0));
        self.starred_total = self.db.starred_count().unwrap_or(0);
        self.reload_articles();
    }

    /// The stories the list is showing, as a database filter (no limit).
    fn list_filter(&self) -> ArticleFilter {
        let mut filter = ArticleFilter {
            search_query: Some(self.search_query.clone()).filter(|q| !q.trim().is_empty()),
            unread_first: self.unread_first,
            ..Default::default()
        };
        match self.active_filter {
            ActiveFilter::All => {}
            ActiveFilter::Unread => filter.unread_only = true,
            ActiveFilter::Starred => filter.starred_only = true,
            ActiveFilter::Folder(folder_id) => filter.folder_id = Some(folder_id),
            ActiveFilter::Feed(feed_id) => filter.feed_id = Some(feed_id),
            ActiveFilter::Tag(tag_id) => filter.tag_id = Some(tag_id),
        }
        filter
    }

    /// Reloads the story list: only the part that's shown
    /// (`article_render_limit` stories), plus the total for the counts.
    /// Reading every matching story would take seconds once the archive
    /// holds a few hundred thousand.
    fn reload_articles(&mut self) {
        let filter = self.list_filter();
        self.article_total = self.db.count_articles(&filter).unwrap_or(0);
        self.load_list_page(&filter);

        // The open story stays open while it's part of this view, even if
        // newer stories pushed it past the loaded part: then the list loads
        // down to it, so the arrow keys continue from where it is.
        self.open_article = None;
        let Some(id) = self.selected_article_id else {
            return;
        };
        if let Some(article) = self.articles.iter().find(|a| a.id == id) {
            self.open_article = Some(article.clone());
            return;
        }
        let only_it = ArticleFilter { article_id: Some(id), ..filter.clone() };
        let Some(article) = self.db.get_articles(&only_it).ok().and_then(|a| a.into_iter().next()) else {
            return; // not in this view
        };
        if let Ok(position) = self.db.count_before(&filter, id) {
            self.article_render_limit = (position / ARTICLE_PAGE_SIZE + 1) * ARTICLE_PAGE_SIZE;
            self.load_list_page(&filter);
        }
        self.open_article = Some(article);
    }

    /// Loads the first `article_render_limit` stories of `filter`.
    ///
    /// Reloading the view that's showing (after a refresh, a story moving
    /// to a tag, ...) keeps the stories where they are in the list rather
    /// than sorting them again: with Unread first, every story read since
    /// would otherwise move down to the read ones, changing the list around
    /// the reader. New stories go in where the database puts them, stories
    /// that left the view go. The order is sorted afresh when the view
    /// changes (another feed, a search, Unread first switched).
    fn load_list_page(&mut self, filter: &ArticleFilter) {
        let page = ArticleFilter { limit: Some(self.article_render_limit), ..filter.clone() };
        let fresh = self.db.get_articles(&page).unwrap_or_default();

        let view = ListView {
            filter: self.active_filter.clone(),
            search: self.search_query.clone(),
            unread_first: self.unread_first,
        };
        if self.list_view.as_ref() != Some(&view) {
            self.list_view = Some(view);
            self.list_generation += 1;
            self.articles = fresh;
            return;
        }

        // Shown stories the new page doesn't reach (with Unread first, read
        // ones moved further down) are still shown, if they're in the view
        let fresh_ids: HashSet<i64> = fresh.iter().map(|a| a.id).collect();
        let beyond: Vec<i64> = self.articles.iter().map(|a| a.id).filter(|id| !fresh_ids.contains(id)).collect();
        let still_in = if beyond.is_empty() {
            Vec::new()
        } else {
            let only_them = ArticleFilter { article_ids: Some(beyond), ..filter.clone() };
            self.db.get_articles(&only_them).unwrap_or_default()
        };
        self.articles = keep_order(&self.articles, fresh, still_in);
        self.article_render_limit = self.article_render_limit.max(self.articles.len());
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        let previous_status = self.status_message.clone();
        let task = self.handle_message(message);

        // Notifications off: every message is dropped here, wherever it came from
        if !self.notifications {
            self.status_message = None;
        }

        // Any new status message starts its own auto-dismiss timer. The timer only
        // clears the message it was started for, so a newer message gets its own
        // full time on screen.
        if self.status_message.is_some() && self.status_message != previous_status {
            self.status_generation += 1;
            let generation = self.status_generation;
            let timeout = Task::perform(tokio::time::sleep(STATUS_TIMEOUT), move |_| {
                Message::StatusTimedOut(generation)
            });
            return Task::batch([task, timeout]);
        }
        task
    }

    fn handle_message(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::TagsSorted(result) => {
                match result {
                    Ok(_) => {
                        self.reload_data();
                        Task::none()
                    }
                    Err(e) => {
                        tracing::warn!("Sorting stories into tags failed: {}", e);
                        Task::none()
                    }
                }
            }
            Message::CorrectTag(article_id, tag_id, is_tag) => {
                let name = self.tag_views.iter().find(|t| t.id == tag_id).map(|t| t.name.clone()).unwrap_or_default();
                match self.db.correct_tag(article_id, tag_id, is_tag) {
                    Ok(()) => {
                        self.reload_data();
                        // It has likely left this view; it stays open to read
                        if self.open_article.is_none() && self.selected_article_id == Some(article_id) {
                            self.open_article = self.db.get_article(article_id).ok().flatten();
                        }
                        let message = if is_tag {
                            format!("Moved to {}. The trainer will learn from this.", name)
                        } else {
                            format!("Taken out of {}. The trainer will learn from this.", name)
                        };
                        self.status_message = Some((message, false));
                    }
                    Err(e) => self.status_message = Some((format!("Couldn't change the story's tag: {}", e), true)),
                }
                Task::none()
            }
            Message::SelectFilter(filter) => {
                self.active_filter = filter;
                self.article_render_limit = ARTICLE_PAGE_SIZE;
                self.reload_articles();
                Task::none()
            }
            Message::SelectArticle(article_id) => {
                let other_story = self.selected_article_id != Some(article_id);
                self.selected_article_id = Some(article_id);
                self.mark_opened_story_read(article_id);
                self.open_article = self.articles.iter().find(|a| a.id == article_id).cloned();
                // The list holds no story bodies; load just this one
                let blocks = self
                    .db
                    .get_article(article_id)
                    .ok()
                    .flatten()
                    .map(|article| reader_blocks(&article))
                    .unwrap_or_default();
                let had_images = !self.story_images.is_empty();
                self.prune_story_images(&blocks);
                (self.reader_texts, self.reader_links) = blocks
                    .iter()
                    .filter_map(|block| match block {
                        Block::Text { text, links } => Some((
                            text_editor::Content::with_text(text),
                            std::sync::Arc::new(links.clone()),
                        )),
                        Block::Image { .. } => None,
                    })
                    .unzip();
                self.pressed_link = None;
                self.menu_link = None;
                // Like a browser on a new page: a different story closes the
                // find bar and its highlights. (Reopening the same story keeps
                // them, with the matches found again in its fresh text.)
                if other_story {
                    self.find = None;
                } else {
                    self.update_find_matches();
                }
                self.reader_text_menu = None;
                self.reader_body = Some((article_id, blocks));
                // A new story starts at its top (the reader's scroll position
                // otherwise carries over from the previous one)
                let to_top = then_redraw(scrollable::snap_to(reader_scroll_id(), scrollable::RelativeOffset::START));
                if had_images {
                    Task::batch([to_top, release_memory_soon()])
                } else {
                    to_top
                }
            }
            Message::ScrollReader(dy) => {
                // Not while a dialog is up: it covers the reader
                if self.settings.is_some() || self.add_feed.is_some() || self.editing_feed.is_some() {
                    return Task::none();
                }
                then_redraw(scrollable::scroll_by(reader_scroll_id(), scrollable::AbsoluteOffset { x: 0.0, y: dy }))
            }
            Message::SelectAdjacentStory(forward) => {
                // Not while a dialog or rename field is up: the arrows belong there
                if self.settings.is_some()
                    || self.add_feed.is_some()
                    || self.editing_feed.is_some()
                    || self.renaming_feed.is_some()
                    || self.renaming_folder.is_some()
                    || self.articles.is_empty()
                {
                    return Task::none();
                }
                let position = |app: &Self| {
                    app.selected_article_id
                        .and_then(|id| app.articles.iter().position(|a| a.id == id))
                };
                // Stepping past the loaded part of the list loads more
                if forward
                    && position(self).is_some_and(|i| i + 1 == self.articles.len())
                    && self.articles.len() < self.article_total
                {
                    self.article_render_limit += ARTICLE_PAGE_SIZE;
                    self.reload_articles();
                }
                let current = position(self);
                let target = match (current, forward) {
                    // Nothing open yet: either arrow starts at the top
                    (None, _) => 0,
                    (Some(i), true) if i + 1 < self.articles.len() => i + 1,
                    (Some(i), false) if i > 0 => i - 1,
                    _ => return Task::none(), // already at the end
                };
                self.feed_menu = None;
                self.folder_menu = None;
                self.tag_menu = None;
                self.article_menu = None;
                let id = self.articles[target].id;
                let from = current.map(|i| self.articles[i].id);
                let select = self.update(Message::SelectArticle(id));
                // The whole list moves by one story, so the selection keeps
                // its place on screen and the stories after it stay in view
                let scroll = match from {
                    Some(from) => scroll_by_step(article_list_scroll_id(), story_card_id(from), story_card_id(id)),
                    None => scroll_into_view(article_list_scroll_id(), story_card_id(id)),
                };
                Task::batch([select, then_redraw(scroll)])
            }
            Message::LoadStoryImage(url) => {
                match self.story_images.get(&url) {
                    None => {
                        self.story_images.insert(url.clone(), ImageState::Loading);
                    }
                    Some(&ImageState::Released { width, height }) => {
                        self.story_images.insert(url.clone(), ImageState::Reloading { width, height });
                    }
                    Some(_) => return Task::none(), // already loaded or loading
                }
                self.image_queue.push_back(url);
                self.start_image_downloads()
            }
            Message::ReaderTextAction(index, action) => {
                // Read-only: allow selecting, moving, clicking, but never editing
                if !action.is_edit() {
                    let is_click = matches!(action, text_editor::Action::Click(_));
                    if let Some(content) = self.reader_texts.get_mut(index) {
                        content.perform(action);
                    }
                    // A click on a link opens it on release; any other
                    // action (a drag to select, keys) cancels that
                    self.pressed_link = if is_click { self.link_at_cursor(index) } else { None };
                }
                Task::none()
            }
            Message::ReaderMouseReleased => {
                match self.pressed_link.take() {
                    Some(url) => open_link(&url, self.link_profile.clone()),
                    None => Task::none(),
                }
            }
            Message::OpenReaderTextMenu(index, position) => {
                self.feed_menu = None;
                self.folder_menu = None;
                self.tag_menu = None;
                self.article_menu = None;
                self.reader_text_menu = Some(index);
                self.pressed_link = None;
                // Whether the right click is on a link. Finding out moves the
                // text cursor there, so not while text is selected (the menu's
                // Copy is for the selection then).
                self.menu_link = None;
                if let Some(content) = self.reader_texts.get_mut(index) {
                    if content.selection().is_none() {
                        content.perform(text_editor::Action::Click(position));
                        self.menu_link = self.link_at_cursor(index);
                    }
                }
                Task::none()
            }
            Message::CopyLink(url) => {
                self.reader_text_menu = None;
                iced::clipboard::write(url)
            }
            Message::CloseReaderTextMenu => {
                self.reader_text_menu = None;
                Task::none()
            }
            Message::CopyReaderSelection(index) => {
                self.reader_text_menu = None;
                match self.reader_texts.get(index).and_then(|content| content.selection()) {
                    Some(selection) => iced::clipboard::write(selection),
                    None => Task::none(),
                }
            }
            Message::SelectAllReaderText(index) => {
                self.reader_text_menu = None;
                if let Some(content) = self.reader_texts.get_mut(index) {
                    content.perform(text_editor::Action::SelectAll);
                }
                Task::none()
            }
            Message::StoryImageLoaded(url, result) => {
                self.image_downloads.remove(&url);
                let next = self.start_image_downloads();
                // Ignore downloads for a story that's no longer open
                if let Some(state) = self.story_images.get_mut(&url) {
                    self.image_loads += 1;
                    *state = match result {
                        Ok(StoryImage::Raster { width, height, pixels }) => ImageState::Raster {
                            handle: iced::widget::image::Handle::from_rgba(width, height, pixels),
                            width,
                            height,
                            order: self.image_loads,
                        },
                        Err(e) => {
                            tracing::debug!("Story image {} failed: {}", url, e);
                            ImageState::Failed
                        }
                    };
                    if self.release_story_images_over_budget(&url) {
                        return Task::batch([next, release_memory_soon()]);
                    }
                }
                next
            }
            Message::FeedAdded(result) => {
                self.syncs_running = self.syncs_running.saturating_sub(1);
                // Reload either way: on a failed first fetch the feed is still added
                self.reload_data();
                match result {
                    Ok((feed_id, url)) => {
                        let name = self
                            .feeds
                            .iter()
                            .find(|f| f.id == feed_id)
                            .map(|f| f.title.clone())
                            .unwrap_or(url);
                        self.status_message = Some((format!("Subscribed to '{}'", name), false));
                    }
                    Err(e) => {
                        self.status_message = Some((e, true));
                    }
                }
                Task::none()
            }
            Message::ArticleListResized(width) => {
                self.article_list_width = width;
                Task::none()
            }
            Message::ArticleListResizeEnded => {
                let _ = self
                    .db
                    .set_setting(ARTICLE_LIST_WIDTH_SETTING, &self.article_list_width.to_string());
                Task::none()
            }
            Message::OpenSettings => {
                self.feed_menu = None;
                self.folder_menu = None;
                self.tag_menu = None;
                self.article_menu = None;
                self.reader_text_menu = None;
                self.settings = Some(SettingsState {
                    keep_starred: true,
                    confirm_clear: None,
                    choosing_file: false,
                    import_result: None,
                    export_result: None,
                    firefox_profiles: browser::firefox_profiles(),
                });
                Task::none()
            }
            Message::CloseSettings => {
                self.settings = None;
                Task::none()
            }
            Message::SetKeepStarred(keep) => {
                if let Some(settings) = &mut self.settings {
                    settings.keep_starred = keep;
                }
                Task::none()
            }
            Message::AskClearStories => {
                let total = self.stats.1;
                let starred = self.db.starred_count().unwrap_or(0);
                if let Some(settings) = &mut self.settings {
                    let to_delete = if settings.keep_starred { total - starred } else { total };
                    settings.confirm_clear = Some((to_delete.max(0), starred));
                }
                Task::none()
            }
            Message::CancelClearStories => {
                if let Some(settings) = &mut self.settings {
                    settings.confirm_clear = None;
                }
                Task::none()
            }
            Message::ClearStories => {
                // A refresh in progress would immediately add stories back
                if self.is_syncing() {
                    return Task::none();
                }
                let keep_starred = self.settings.as_ref().is_none_or(|s| s.keep_starred);
                self.settings = None;
                match self.db.clear_stories(keep_starred) {
                    Ok(deleted) => {
                        self.status_message = Some((
                            format!(
                                "Deleted {} archived {}",
                                deleted,
                                if deleted == 1 { "story" } else { "stories" }
                            ),
                            false,
                        ));
                    }
                    Err(e) => {
                        self.status_message = Some((format!("Failed to clear stories: {}", e), true));
                    }
                }
                self.article_render_limit = ARTICLE_PAGE_SIZE;
                self.reload_data();
                self.close_story_if_deleted()
            }
            Message::ImportOpml => {
                if let Some(settings) = &mut self.settings {
                    settings.choosing_file = true;
                    settings.import_result = None;
                }
                Task::perform(
                    async {
                        let file = rfd::AsyncFileDialog::new()
                            .set_title("Import feeds from OPML")
                            .add_filter("OPML files", &["opml", "xml"])
                            .add_filter("All files", &["*"])
                            .pick_file()
                            .await?;
                        let name = file.file_name();
                        let contents = String::from_utf8(file.read().await)
                            .map_err(|_| format!("{} isn't a text file", name));
                        Some(contents.map(|contents| (name, contents)))
                    },
                    Message::OpmlFilePicked,
                )
            }
            Message::OpmlFilePicked(picked) => {
                if let Some(settings) = &mut self.settings {
                    settings.choosing_file = false;
                }
                let Some(picked) = picked else {
                    return Task::none(); // cancelled
                };
                let mut fetch = Task::none();
                let outcome = match picked {
                    Err(e) => (e, true),
                    Ok((name, contents)) => match opml::import_new_feeds(&contents, &self.db) {
                        Err(e) => (format!("Couldn't import {}: {}", name, e), true),
                        Ok(import) => {
                            self.reload_data();
                            // Show where the new feeds went
                            self.expanded_folders.extend(self.folders.iter().map(|f| f.id));
                            self.save_collapsed_folders();
                            let added = import.added.len();
                            let plural = |n: usize, one: &str, many: &str| {
                                format!("{} {}", n, if n == 1 { one } else { many })
                            };
                            let mut message = if added == 0 && import.skipped == 0 {
                                format!("No feeds found in {}.", name)
                            } else if added == 0 {
                                format!(
                                    "Nothing new in {}: you're already subscribed to all {}.",
                                    name,
                                    plural(import.skipped, "feed", "feeds")
                                )
                            } else {
                                let mut m = format!("Added {}", plural(added, "feed", "feeds"));
                                if import.folders_created > 0 {
                                    m += &format!(
                                        " and {}",
                                        plural(import.folders_created, "folder", "folders")
                                    );
                                }
                                m += &format!(" from {}.", name);
                                if import.skipped > 0 {
                                    m += &format!(
                                        " Skipped {} you already have.",
                                        plural(import.skipped, "feed", "feeds")
                                    );
                                }
                                m
                            };
                            if added > 0 {
                                if self.is_syncing() {
                                    message += " Their stories will download on the next refresh.";
                                } else {
                                    message += " Downloading their stories…";
                                    fetch = self.refresh_feeds("the imported feeds".to_string(), import.added);
                                }
                            }
                            (message, false)
                        }
                    },
                };
                match &mut self.settings {
                    Some(settings) => settings.import_result = Some(outcome),
                    // Settings closed while the file chooser was open
                    None => self.status_message = Some(outcome),
                }
                fetch
            }
            Message::ExportOpml => {
                // Snapshot the subscriptions now, so the file matches what was
                // on screen when the button was pressed
                let (opml_text, feed_count) = match opml::export_opml_from_db(&self.db) {
                    Ok(text) => (text, self.feeds.len()),
                    Err(e) => {
                        if let Some(settings) = &mut self.settings {
                            settings.export_result = Some((format!("Couldn't export: {}", e), true));
                        }
                        return Task::none();
                    }
                };
                if let Some(settings) = &mut self.settings {
                    settings.choosing_file = true;
                    settings.export_result = None;
                }
                let file_name = format!(
                    "shreader-feeds-{}.opml",
                    chrono::Local::now().format("%Y-%m-%d")
                );
                Task::perform(
                    async move {
                        let file = rfd::AsyncFileDialog::new()
                            .set_title("Export feeds to OPML")
                            .set_file_name(&file_name)
                            .add_filter("OPML files", &["opml"])
                            .save_file()
                            .await?;
                        let name = file.file_name();
                        Some(
                            file.write(opml_text.as_bytes())
                                .await
                                .map(|()| (name.clone(), feed_count))
                                .map_err(|e| format!("Couldn't save {}: {}", name, e)),
                        )
                    },
                    Message::OpmlExported,
                )
            }
            Message::OpmlExported(saved) => {
                if let Some(settings) = &mut self.settings {
                    settings.choosing_file = false;
                }
                let Some(saved) = saved else {
                    return Task::none(); // cancelled
                };
                let outcome = match saved {
                    Ok((name, feeds)) => (
                        format!(
                            "Saved {} {} to {}.",
                            feeds,
                            if feeds == 1 { "feed" } else { "feeds" },
                            name
                        ),
                        false,
                    ),
                    Err(e) => (e, true),
                };
                match &mut self.settings {
                    Some(settings) => settings.export_result = Some(outcome),
                    None => self.status_message = Some(outcome),
                }
                Task::none()
            }
            Message::ReleaseMemory => {
                release_memory();
                Task::none()
            }
            Message::OpenAddFeed => {
                self.feed_menu = None;
                self.folder_menu = None;
                self.tag_menu = None;
                self.article_menu = None;
                let folder_id = self.default_new_feed_folder();
                self.add_feed = Some(AddFeedDialog {
                    url: String::new(),
                    name: String::new(),
                    name_edited: false,
                    folder: self
                        .folder_choices()
                        .into_iter()
                        .find(|c| c.id == folder_id)
                        .unwrap_or_else(uncategorized_choice),
                    lookup: FeedLookup::Idle,
                    lookup_generation: 0,
                    error: None,
                    found: Vec::new(),
                });
                text_input::focus(text_input::Id::new(ADD_FEED_URL_INPUT_ID))
            }
            Message::AddFeedUrlChanged(value) => {
                let Some(dialog) = &mut self.add_feed else {
                    return Task::none();
                };
                dialog.url = value;
                dialog.error = None;
                dialog.found.clear();
                dialog.lookup_generation += 1;
                // A name filled in from the previous URL no longer applies
                if !dialog.name_edited {
                    dialog.name.clear();
                }
                // Already subscribed is fine, in another folder (see
                // `add_feed_dialog_view`), so it's looked up all the same
                let url = normalize_feed_url(&dialog.url);
                if url.is_some() {
                    dialog.lookup = FeedLookup::Pending;
                    // Wait for typing to pause rather than fetching on every keystroke
                    let generation = dialog.lookup_generation;
                    Task::perform(tokio::time::sleep(FEED_LOOKUP_DELAY), move |_| {
                        Message::AddFeedLookupDue(generation)
                    })
                } else {
                    dialog.lookup = FeedLookup::Idle;
                    Task::none()
                }
            }
            Message::AddFeedLookupDue(generation) => {
                let Some(dialog) = &self.add_feed else {
                    return Task::none();
                };
                if generation != dialog.lookup_generation {
                    return Task::none(); // URL changed again since; a newer lookup is queued
                }
                let Some(url) = normalize_feed_url(&dialog.url) else {
                    return Task::none();
                };
                let fetcher = self.fetcher.clone();
                Task::perform(async move { fetcher.preview(&url).await }, move |result| {
                    Message::AddFeedLookupDone(generation, result)
                })
            }
            Message::AddFeedLookupDone(generation, result) => {
                let Some(dialog) = &mut self.add_feed else {
                    return Task::none();
                };
                if generation != dialog.lookup_generation {
                    return Task::none();
                }
                match result {
                    Ok(Discovery::Feed(preview)) => {
                        dialog.lookup = FeedLookup::Found { story_count: preview.story_count, from_page: false };
                        if !dialog.name_edited {
                            dialog.name = preview.title.unwrap_or_default();
                        }
                    }
                    // A web page: its (first) feed is what's added
                    Ok(Discovery::Page(feeds)) => {
                        let first = feeds[0].clone();
                        dialog.found = feeds;
                        return self.update(Message::AddFeedChooseFound(first));
                    }
                    Err(e) => dialog.lookup = FeedLookup::Failed(e),
                }
                Task::none()
            }
            Message::AddFeedChooseFound(feed) => {
                if let Some(dialog) = &mut self.add_feed {
                    // Set directly, not as an edit: no new lookup
                    dialog.url = feed.url;
                    dialog.error = None;
                    dialog.lookup = FeedLookup::Found { story_count: feed.preview.story_count, from_page: true };
                    if !dialog.name_edited {
                        dialog.name = feed.preview.title.unwrap_or_default();
                    }
                }
                Task::none()
            }
            Message::AddFeedNameChanged(value) => {
                if let Some(dialog) = &mut self.add_feed {
                    // Clearing the name hands it back to the auto-fill
                    dialog.name_edited = !value.trim().is_empty();
                    dialog.name = value;
                    dialog.error = None;
                }
                Task::none()
            }
            Message::AddFeedFolderSelected(choice) => {
                if let Some(dialog) = &mut self.add_feed {
                    dialog.folder = choice;
                }
                Task::none()
            }
            Message::SubmitAddFeed => {
                let Some(dialog) = &mut self.add_feed else {
                    return Task::none();
                };
                let Some(url) = normalize_feed_url(&dialog.url) else {
                    dialog.error = Some(
                        "Enter a feed address, e.g. https://example.com/feed.xml".to_string(),
                    );
                    return Task::none();
                };
                let folder_id = dialog.folder.id;
                let name = dialog.name.trim().to_string();
                if self.feed_in_folder(&url, folder_id, None).is_some() {
                    let error = format!(
                        "It's already in {}. Choose another folder to add a second copy.",
                        self.folder_label(folder_id)
                    );
                    if let Some(dialog) = &mut self.add_feed {
                        dialog.error = Some(error);
                    }
                    return Task::none();
                }
                self.add_feed = None;
                if let Some(id) = folder_id {
                    self.expanded_folders.insert(id);
                }
                // An empty name lets the first sync fill in the feed's own title
                self.subscribe(url, (!name.is_empty()).then_some(name), folder_id)
            }
            Message::CancelAddFeed => {
                self.add_feed = None;
                Task::none()
            }
            Message::RefreshClicked => {
                if self.is_syncing() {
                    return Task::none();
                }
                self.syncs_running += 1;
                let db_clone = self.db.clone();
                let fetcher_clone = self.fetcher.clone();

                Task::perform(
                    async move {
                        fetcher_clone
                            .sync_all_feeds(&db_clone)
                            .await
                            .map_err(|e| e.to_string())
                    },
                    Message::SyncFinished,
                )
            }
            Message::AutoRefreshTick => {
                // Skipped if a refresh is already running; the next tick catches up
                if self.feeds.is_empty() {
                    return Task::none();
                }
                self.update(Message::RefreshClicked)
            }
            Message::OpenFind => {
                if self.reader_body.is_none() {
                    return Task::none(); // no story open
                }
                if self.find.is_none() {
                    self.find = Some(FindState::default());
                }
                let id = text_input::Id::new(FIND_INPUT_ID);
                Task::batch([text_input::focus(id.clone()), text_input::select_all(id)])
            }
            Message::FindQueryChanged(query) => {
                if let Some(find) = &mut self.find {
                    find.query = query;
                }
                self.update_find_matches();
                self.scroll_to_find_match()
            }
            Message::FindNext | Message::FindPrevious => {
                let forward = matches!(message, Message::FindNext);
                let Some(find) = &mut self.find else {
                    return Task::none();
                };
                let total = find.total();
                if total == 0 {
                    return Task::none();
                }
                find.current = if forward { (find.current + 1) % total } else { (find.current + total - 1) % total };
                self.scroll_to_find_match()
            }
            Message::CloseFind => {
                self.find = None;
                Task::none()
            }
            Message::WindowCloseRequested => {
                // With a tray to come back from: close just the window, and
                // keep running (and refreshing). Otherwise, quit.
                if !(self.tray && self.keep_in_tray) {
                    return iced::exit();
                }
                self.feed_menu = None;
                self.folder_menu = None;
                self.tag_menu = None;
                self.article_menu = None;
                self.reader_text_menu = None;
                match self.main_window.take() {
                    Some(id) => iced::window::close(id),
                    None => Task::none(),
                }
            }
            Message::Desktop(crate::desktop::Command::Show) => match self.main_window {
                Some(id) => iced::window::gain_focus(id),
                None => self.open_main_window(),
            },
            Message::Desktop(crate::desktop::Command::Refresh) => self.update(Message::RefreshClicked),
            Message::Desktop(crate::desktop::Command::Quit) | Message::Quit => iced::exit(),
            Message::SetKeepInTray(on) => {
                self.keep_in_tray = on;
                let _ = self.db.set_setting(KEEP_IN_TRAY_SETTING, if on { "true" } else { "false" });
                Task::none()
            }
            Message::JumpToOldestUnread => {
                let unread = ArticleFilter { unread_only: true, ..self.list_filter() };
                let count = self.db.count_articles(&unread).unwrap_or(0);
                let oldest = count.checked_sub(1).and_then(|last| {
                    let only_it = ArticleFilter { limit: Some(1), offset: Some(last), ..unread };
                    self.db.get_articles(&only_it).ok()?.into_iter().next()
                });
                let Some(oldest) = oldest else {
                    self.status_message = Some(("No unread stories here.".to_string(), false));
                    return Task::none();
                };
                // Past the loaded part of the list: load down to it (as
                // `reload_articles` does for the open story)
                if !self.articles.iter().any(|a| a.id == oldest.id) {
                    self.selected_article_id = Some(oldest.id);
                    self.reload_articles();
                }
                let select = self.update(Message::SelectArticle(oldest.id));
                let scroll = scroll_into_view(article_list_scroll_id(), story_card_id(oldest.id));
                Task::batch([select, then_redraw(scroll)])
            }
            Message::ToggleUnreadFirst => {
                self.unread_first = !self.unread_first;
                let _ = self
                    .db
                    .set_setting(UNREAD_FIRST_SETTING, if self.unread_first { "true" } else { "false" });
                // A different order: start again from the top
                self.article_render_limit = ARTICLE_PAGE_SIZE;
                self.reload_articles();
                then_redraw(scrollable::snap_to(article_list_scroll_id(), scrollable::RelativeOffset::START))
            }
            Message::SetLightMode(on) => {
                self.light_mode = on;
                let _ = self.db.set_setting(THEME_SETTING, if on { "light" } else { "dark" });
                Task::none()
            }
            Message::SetNotifications(on) => {
                self.notifications = on;
                let _ = self.db.set_setting(NOTIFICATIONS_SETTING, if on { "true" } else { "false" });
                Task::none()
            }
            Message::SetLinkOpener(opener) => {
                self.link_profile = match opener {
                    LinkOpener::DefaultBrowser => None,
                    LinkOpener::Firefox(profile) => Some(profile.dir),
                };
                let dir = self.link_profile.as_deref().map(|d| d.to_string_lossy().into_owned());
                let _ = self.db.set_setting(OPEN_LINKS_SETTING, dir.as_deref().unwrap_or(""));
                Task::none()
            }
            Message::SetLoadImages(on) => {
                self.load_images = on;
                let _ = self.db.set_setting(LOAD_IMAGES_SETTING, if on { "true" } else { "false" });
                Task::none()
            }
            Message::SetAutoRefresh(on) => {
                self.auto_refresh = on;
                let _ = self.db.set_setting(AUTO_REFRESH_SETTING, if on { "true" } else { "false" });
                Task::none()
            }
            Message::SetAutoRefreshInterval(RefreshInterval(minutes)) => {
                self.auto_refresh_minutes = minutes;
                let _ = self.db.set_setting(AUTO_REFRESH_MINUTES_SETTING, &minutes.to_string());
                Task::none()
            }
            Message::SyncFinished(result) => {
                self.syncs_running = self.syncs_running.saturating_sub(1);
                match result {
                    Ok(summaries) => {
                        let total_inserted: usize = summaries.iter().map(|s| s.articles_inserted).sum();
                        let total_updated: usize = summaries.iter().map(|s| s.articles_updated).sum();
                        let mut failed: Vec<&str> = summaries
                            .iter()
                            .filter(|s| s.error.is_some())
                            .map(|s| s.feed_title.as_str())
                            .collect();
                        failed.sort_unstable_by_key(|t| t.to_lowercase());
                        let mut message = format!(
                            "Sync complete: {} new {} archived, {} updated.",
                            total_inserted,
                            if total_inserted == 1 { "story" } else { "stories" },
                            total_updated
                        );
                        if !failed.is_empty() {
                            const NAMED: usize = 5;
                            let mut names = failed.iter().take(NAMED).copied().collect::<Vec<_>>().join(", ");
                            if failed.len() > NAMED {
                                names += &format!(" and {} more", failed.len() - NAMED);
                            }
                            message += &format!(
                                " {} feed{} couldn't be refreshed: {}.",
                                failed.len(),
                                if failed.len() == 1 { "" } else { "s" },
                                names
                            );
                        }
                        message += &held_back_note(&summaries);
                        self.status_message = Some((message, !failed.is_empty()));
                        self.reload_data();
                        return self.sort_into_tags();
                    }
                    Err(e) => {
                        self.status_message = Some((format!("Sync failed: {}", e), true));
                    }
                }
                Task::none()
            }
            Message::SearchChanged(query) => {
                self.search_query = query;
                self.article_render_limit = ARTICLE_PAGE_SIZE;
                self.reload_articles();
                Task::none()
            }
            Message::ToggleStar(article_id) => {
                let _ = self.db.toggle_article_starred(article_id);
                self.reload_data();
                Task::none()
            }
            Message::ToggleRead(article_id) => {
                if let Ok(Some(art)) = self.db.get_article(article_id) {
                    let _ = self.db.set_article_read(article_id, !art.is_read);
                    self.reload_data();
                }
                Task::none()
            }
            Message::OpenArticleMenu(article_id) => {
                self.feed_menu = None;
                self.folder_menu = None;
                self.tag_menu = None;
                self.reader_text_menu = None;
                self.article_menu = Some(article_id);
                Task::none()
            }
            Message::CloseArticleMenu => {
                self.article_menu = None;
                Task::none()
            }
            Message::SetArticleRead(article_id, is_read) => {
                self.article_menu = None;
                if let Err(e) = self.db.set_article_read(article_id, is_read) {
                    self.status_message = Some((format!("Failed to update story: {}", e), true));
                }
                self.reload_data();
                Task::none()
            }
            Message::OpenArticleInBrowser(url) => {
                self.article_menu = None;
                Task::done(Message::OpenUrl(url))
            }
            Message::SetFeedRead(feed_id, is_read) => {
                self.feed_menu = None;
                if let Err(e) = self.db.set_articles_read_state(Some(feed_id), None, is_read) {
                    self.status_message = Some((format!("Failed to update stories: {}", e), true));
                }
                self.reload_data();
                Task::none()
            }
            Message::SetFolderRead(folder_id, is_read) => {
                self.folder_menu = None;
                self.tag_menu = None;
                if let Err(e) = self.db.set_articles_read_state(None, Some(folder_id), is_read) {
                    self.status_message = Some((format!("Failed to update stories: {}", e), true));
                }
                self.reload_data();
                Task::none()
            }
            Message::RefreshFeed(feed_id) => {
                self.feed_menu = None;
                let name = self
                    .feeds
                    .iter()
                    .find(|f| f.id == feed_id)
                    .map(|f| format!("'{}'", f.title))
                    .unwrap_or_else(|| "feed".to_string());
                self.refresh_feeds(name, vec![feed_id])
            }
            Message::RefreshFolder(folder_id) => {
                self.folder_menu = None;
                self.tag_menu = None;
                let name = self
                    .folders
                    .iter()
                    .find(|f| f.id == folder_id)
                    .map(|f| format!("'{}'", f.name))
                    .unwrap_or_else(|| "folder".to_string());
                let feed_ids = self.feed_ids_in(Some(folder_id));
                self.refresh_feeds(name, feed_ids)
            }
            Message::PartialRefreshFinished(name, result) => {
                self.syncs_running = self.syncs_running.saturating_sub(1);
                self.status_message = Some(match result {
                    Ok(summaries) => {
                        let inserted: usize = summaries.iter().map(|s| s.articles_inserted).sum();
                        let failed: Vec<&str> = summaries
                            .iter()
                            .filter(|s| s.error.is_some())
                            .map(|s| s.feed_title.as_str())
                            .collect();
                        let new_stories = match inserted {
                            0 => "no new stories".to_string(),
                            1 => "1 new story".to_string(),
                            n => format!("{} new stories", n),
                        };
                        let held_back = held_back_note(&summaries);
                        match (failed.len(), summaries.len()) {
                            (0, _) => (format!("Refreshed {}: {}.{}", name, new_stories, held_back), false),
                            // A single feed: say why it failed
                            (_, 1) => (
                                format!(
                                    "Couldn't refresh {}: {}",
                                    name,
                                    summaries[0].error.as_deref().unwrap_or("unknown error")
                                ),
                                true,
                            ),
                            (n, _) => (
                                format!(
                                    "Refreshed {}: {}. {} feed{} failed: {}.{}",
                                    name,
                                    new_stories,
                                    n,
                                    if n == 1 { "" } else { "s" },
                                    failed.join(", "),
                                    held_back
                                ),
                                true,
                            ),
                        }
                    }
                    Err(e) => (format!("Couldn't refresh {}: {}", name, e), true),
                });
                self.reload_data();
                self.sort_into_tags()
            }
            Message::DeleteFeed(feed_id) => {
                self.feed_menu = None;
                if self.renaming_feed.as_ref().is_some_and(|(id, _)| *id == feed_id) {
                    self.renaming_feed = None;
                }
                let title = self
                    .feeds
                    .iter()
                    .find(|f| f.id == feed_id)
                    .map(|f| f.title.clone())
                    .unwrap_or_else(|| "Feed".to_string());
                match self.db.delete_feed(feed_id) {
                    Ok(()) => {
                        self.status_message = Some((format!("Deleted '{}'", title), false));
                    }
                    Err(e) => {
                        self.status_message =
                            Some((format!("Failed to delete '{}': {}", title, e), true));
                    }
                }
                if self.active_filter == ActiveFilter::Feed(feed_id) {
                    self.active_filter = ActiveFilter::All;
                }
                self.reload_data();
                self.close_story_if_deleted()
            }
            Message::OpenFeedMenu(feed_id) => {
                self.folder_menu = None;
                self.tag_menu = None;
                self.article_menu = None;
                self.reader_text_menu = None;
                self.feed_menu = Some(FeedMenu { feed_id, page: FeedMenuPage::Main });
                Task::none()
            }
            Message::CloseFeedMenu => {
                self.feed_menu = None;
                Task::none()
            }
            Message::AskDeleteFeed(feed_id) => {
                self.feed_menu = Some(FeedMenu { feed_id, page: FeedMenuPage::ConfirmDelete });
                Task::none()
            }
            Message::StartRenameFeed(feed_id) => {
                self.feed_menu = None;
                let title = self
                    .feeds
                    .iter()
                    .find(|f| f.id == feed_id)
                    .map(|f| f.title.clone())
                    .unwrap_or_default();
                self.renaming_folder = None;
                self.renaming_feed = Some((feed_id, title));
                let id = text_input::Id::new(RENAME_FEED_INPUT_ID);
                Task::batch([text_input::focus(id.clone()), text_input::select_all(id)])
            }
            Message::RenameFeedInputChanged(value) => {
                if let Some((_, title)) = &mut self.renaming_feed {
                    *title = value;
                }
                Task::none()
            }
            Message::SubmitRenameFeed => {
                if let Some((feed_id, title)) = self.renaming_feed.take() {
                    let title = title.trim();
                    // An empty name would also let the next sync replace it with the
                    // feed's own title, so treat it as "cancel"
                    if !title.is_empty() {
                        if let Err(e) = self.db.rename_feed(feed_id, title) {
                            self.status_message = Some((format!("Failed to rename feed: {}", e), true));
                        }
                        self.reload_data();
                    }
                }
                Task::none()
            }
            Message::ShowMoveToMenu(feed_id) => {
                self.feed_menu = Some(FeedMenu { feed_id, page: FeedMenuPage::MoveTo });
                Task::none()
            }
            Message::FeedMenuBack(feed_id) => {
                self.feed_menu = Some(FeedMenu { feed_id, page: FeedMenuPage::Main });
                Task::none()
            }
            Message::MoveFeedTo(feed_id, folder_id) => {
                self.feed_menu = None;
                // Same path as dropping onto a folder header: goes to the end of
                // the folder, with a "Moved … into …" toast
                self.drop_feed(feed_id, DropTarget::Folder(folder_id));
                Task::none()
            }
            Message::OpenEditFeed(feed_id) => {
                self.feed_menu = None;
                self.renaming_feed = None;
                if let Some(feed) = self.feeds.iter().find(|f| f.id == feed_id) {
                    self.editing_feed = Some(EditFeedDialog {
                        feed_id,
                        title: feed.title.clone(),
                        url: feed.url.clone(),
                        error: None,
                    });
                    return text_input::focus(text_input::Id::new(EDIT_FEED_TITLE_INPUT_ID));
                }
                Task::none()
            }
            Message::EditFeedTitleChanged(value) => {
                if let Some(dialog) = &mut self.editing_feed {
                    dialog.title = value;
                    dialog.error = None;
                }
                Task::none()
            }
            Message::EditFeedUrlChanged(value) => {
                if let Some(dialog) = &mut self.editing_feed {
                    dialog.url = value;
                    dialog.error = None;
                }
                Task::none()
            }
            Message::SaveEditFeed => {
                let Some(dialog) = &mut self.editing_feed else {
                    return Task::none();
                };
                let title = dialog.title.trim().to_string();
                let url = dialog.url.trim().to_string();

                if title.is_empty() {
                    dialog.error = Some("Name can't be empty.".to_string());
                    return Task::none();
                }
                match url::Url::parse(&url) {
                    Ok(parsed) if matches!(parsed.scheme(), "http" | "https") => {}
                    _ => {
                        dialog.error =
                            Some("Feed URL must be a full http:// or https:// address.".to_string());
                        return Task::none();
                    }
                }
                let feed_id = dialog.feed_id;
                let folder_id = self.feeds.iter().find(|f| f.id == feed_id).and_then(|f| f.folder_id);
                if self.feed_in_folder(&url, folder_id, Some(feed_id)).is_some() {
                    let error = format!("{} already has a feed with that URL.", self.folder_label(folder_id));
                    if let Some(dialog) = &mut self.editing_feed {
                        dialog.error = Some(error);
                    }
                    return Task::none();
                }

                match self.db.update_feed_details(feed_id, &title, &url) {
                    Ok(()) => {
                        self.editing_feed = None;
                        self.reload_data();
                    }
                    Err(e) => {
                        if let Some(dialog) = &mut self.editing_feed {
                            dialog.error = Some(format!("Couldn't save: {}", e));
                        }
                    }
                }
                Task::none()
            }
            Message::Noop => Task::none(),
            Message::CancelRenameFeed => {
                self.renaming_feed = None;
                Task::none()
            }
            Message::CancelEditFeed => {
                self.editing_feed = None;
                Task::none()
            }
            Message::EscapePressed => {
                // From a sub-page (Move to / Delete confirm), Esc goes back first
                if let Some(menu) = self.feed_menu {
                    self.feed_menu = match menu.page {
                        FeedMenuPage::Main => None,
                        _ => Some(FeedMenu { page: FeedMenuPage::Main, ..menu }),
                    };
                }
                if let Some(menu) = self.folder_menu {
                    self.folder_menu = menu
                        .confirm_delete
                        .then_some(FolderMenu { confirm_delete: false, ..menu });
                }
                if let Some(menu) = self.tag_menu {
                    self.tag_menu = menu.confirm_delete.map(|_| TagMenu { confirm_delete: None, ..menu });
                }
                Task::none()
            }
            Message::OpenUrl(url) => {
                self.reader_text_menu = None;
                open_link(&url, self.link_profile.clone())
            }
            Message::LinkNotOpened(e) => {
                self.status_message = Some((e, true));
                Task::none()
            }
            Message::ShowMoreArticles => {
                self.article_render_limit += ARTICLE_PAGE_SIZE;
                self.reload_articles();
                Task::none()
            }
            Message::StatusTimedOut(generation) => {
                if generation == self.status_generation {
                    self.status_message = None;
                }
                Task::none()
            }
            Message::DismissStatus => {
                self.status_message = None;
                Task::none()
            }

            // Folder Handlers
            Message::ToggleFolderExpand(folder_id) => {
                if self.expanded_folders.contains(&folder_id) {
                    self.expanded_folders.remove(&folder_id);
                } else {
                    self.expanded_folders.insert(folder_id);
                }
                self.save_collapsed_folders();
                Task::none()
            }
            Message::ShowNewFolderInput => {
                self.show_new_folder_input = true;
                self.new_folder_input.clear();
                // Immediately focus the input box so the user can type without clicking!
                text_input::focus(text_input::Id::new(FOLDER_INPUT_ID))
            }
            Message::CancelNewFolderInput => {
                self.show_new_folder_input = false;
                self.new_folder_input.clear();
                Task::none()
            }
            Message::NewFolderInputChanged(val) => {
                self.new_folder_input = val;
                Task::none()
            }
            Message::CreateFolderClicked => {
                let name = self.new_folder_input.trim().to_string();
                if !name.is_empty() {
                    match self.db.create_folder(&name) {
                        Ok(id) => {
                            self.expanded_folders.insert(id);
                            self.new_folder_input.clear();
                            self.show_new_folder_input = false;
                            self.status_message = Some((format!("Created folder '{}'", name), false));
                            self.reload_data();
                        }
                        Err(e) => {
                            self.status_message = Some((format!("Failed to create folder: {}", e), true));
                        }
                    }
                }
                Task::none()
            }
            Message::DeleteFolder(folder_id) => {
                self.folder_menu = None;
                self.tag_menu = None;
                if self.renaming_folder.as_ref().is_some_and(|(id, _)| *id == folder_id) {
                    self.renaming_folder = None;
                }
                let (name, feed_count) = self
                    .folders
                    .iter()
                    .find(|f| f.id == folder_id)
                    .map(|f| (f.name.clone(), f.feed_count))
                    .unwrap_or_else(|| ("Folder".to_string(), 0));
                match self.db.delete_folder(folder_id) {
                    Ok(()) => {
                        let moved = match feed_count {
                            0 => String::new(),
                            1 => "; its feed moved to Uncategorized".to_string(),
                            n => format!("; its {} feeds moved to Uncategorized", n),
                        };
                        self.status_message =
                            Some((format!("Deleted folder '{}'{}", name, moved), false));
                    }
                    Err(e) => {
                        self.status_message =
                            Some((format!("Failed to delete folder '{}': {}", name, e), true));
                    }
                }
                self.expanded_folders.remove(&folder_id);
                if self.active_filter == ActiveFilter::Folder(folder_id) {
                    self.active_filter = ActiveFilter::All;
                }
                self.reload_data();
                Task::none()
            }
            Message::OpenTagMenu(tag_id) => {
                self.feed_menu = None;
                self.folder_menu = None;
                self.article_menu = None;
                self.reader_text_menu = None;
                self.tag_menu = Some(TagMenu { tag_id, confirm_delete: None });
                Task::none()
            }
            Message::CloseTagMenu => {
                self.tag_menu = None;
                Task::none()
            }
            Message::AskDeleteTag(tag_id) => {
                let answers = self.db.with_conn(|c| shreader_tags::store::answer_count(c, tag_id)).unwrap_or(0);
                self.tag_menu = Some(TagMenu { tag_id, confirm_delete: Some(answers) });
                Task::none()
            }
            Message::DeleteTag { tag_id, keep_training } => {
                self.tag_menu = None;
                let name = self.tag_views.iter().find(|t| t.id == tag_id).map(|t| t.name.clone()).unwrap_or_default();
                let result = self.db.with_conn(|c| {
                    if keep_training {
                        shreader_tags::store::delete_tag(c, tag_id)
                    } else {
                        shreader_tags::store::delete_tag_and_training(c, tag_id)
                    }
                });
                self.status_message = Some(match result {
                    Ok(()) if keep_training => (
                        format!(
                            "Deleted the {} tag; its stories are back in their folders. Its answers and model are kept: make a tag called {} in the trainer to get them back.",
                            name, name
                        ),
                        false,
                    ),
                    Ok(()) => (
                        format!("Deleted the {} tag, its answers and its model; its stories are back in their folders.", name),
                        false,
                    ),
                    Err(e) => (format!("Couldn't delete the {} tag: {}", name, e), true),
                });
                self.reload_data();
                Task::none()
            }
            Message::SetTagRead(tag_id) => {
                self.tag_menu = None;
                let _ = self.db.set_tag_read(tag_id);
                self.reload_data();
                Task::none()
            }
            Message::OpenFolderMenu(folder_id) => {
                self.feed_menu = None;
                self.tag_menu = None;
                self.article_menu = None;
                self.reader_text_menu = None;
                self.folder_menu = Some(FolderMenu { folder_id, confirm_delete: false });
                Task::none()
            }
            Message::CloseFolderMenu => {
                self.folder_menu = None;
                self.tag_menu = None;
                Task::none()
            }
            Message::AskDeleteFolder(folder_id) => {
                self.folder_menu = Some(FolderMenu { folder_id, confirm_delete: true });
                Task::none()
            }
            Message::StartRenameFolder(folder_id) => {
                self.folder_menu = None;
                self.tag_menu = None;
                self.renaming_feed = None;
                let name = self
                    .folders
                    .iter()
                    .find(|f| f.id == folder_id)
                    .map(|f| f.name.clone())
                    .unwrap_or_default();
                self.renaming_folder = Some((folder_id, name));
                let id = text_input::Id::new(RENAME_FOLDER_INPUT_ID);
                Task::batch([text_input::focus(id.clone()), text_input::select_all(id)])
            }
            Message::RenameFolderInputChanged(value) => {
                if let Some((_, name)) = &mut self.renaming_folder {
                    *name = value;
                }
                Task::none()
            }
            Message::SubmitRenameFolder => {
                let Some((folder_id, name)) = &self.renaming_folder else {
                    return Task::none();
                };
                let (folder_id, name) = (*folder_id, name.trim().to_string());
                // Empty name = cancel, same as feed rename
                if name.is_empty() {
                    self.renaming_folder = None;
                    return Task::none();
                }
                // Folder names are unique. Keep the field open so the name can be fixed.
                if self
                    .folders
                    .iter()
                    .any(|f| f.id != folder_id && f.name.eq_ignore_ascii_case(&name))
                {
                    self.status_message =
                        Some((format!("A folder named '{}' already exists", name), true));
                    return Task::none();
                }
                self.renaming_folder = None;
                if let Err(e) = self.db.rename_folder(folder_id, &name) {
                    self.status_message = Some((format!("Failed to rename folder: {}", e), true));
                }
                self.reload_data();
                Task::none()
            }
            Message::CancelRenameFolder => {
                self.renaming_folder = None;
                Task::none()
            }

            // Drag-and-Drop Handlers
            Message::DragFeedStarted(feed_id) => {
                self.feed_menu = None;
                self.folder_menu = None;
                self.tag_menu = None;
                self.article_menu = None;
                self.dragging_feed = Some(feed_id);
                self.drag_hover_target = None;
                // No status banner here: showing one would push the whole layout down
                // under the cursor. The drag hint lives in the floating badge instead.
                Task::none()
            }
            Message::DragFolderStarted(folder_id) => {
                self.feed_menu = None;
                self.folder_menu = None;
                self.tag_menu = None;
                self.article_menu = None;
                self.dragging_folder = Some(folder_id);
                self.drag_hover_target = None;
                Task::none()
            }
            Message::DragOverTarget(target) => {
                if self.dragging_feed.is_some() || self.dragging_folder.is_some() {
                    self.drag_hover_target = Some(target);
                }
                Task::none()
            }
            Message::DragLeaveTarget(target) => {
                if self.drag_hover_target == Some(target) {
                    self.drag_hover_target = None;
                }
                Task::none()
            }
            // Both release paths end up here. Whichever arrives first performs the
            // drop; the other then finds no drag in progress and does nothing.
            Message::DropOnTarget(target) => {
                self.finish_drag(Some(target));
                Task::none()
            }
            Message::DragFeedDropped => {
                self.finish_drag(self.drag_hover_target);
                Task::none()
            }
        }
    }

    /// Closes the open story if it no longer exists (its feed was deleted or
    /// the archive cleared), rather than leaving it on screen with buttons
    /// that no longer do anything.
    fn close_story_if_deleted(&mut self) -> Task<Message> {
        let Some(id) = self.selected_article_id else {
            return Task::none();
        };
        if matches!(self.db.get_article(id), Ok(Some(_))) {
            return Task::none();
        }
        self.selected_article_id = None;
        self.open_article = None;
        self.reader_body = None;
        self.reader_texts.clear();
        self.reader_text_menu = None;
        if self.article_menu == Some(id) {
            self.article_menu = None;
        }
        self.story_images.clear();
        self.image_queue.clear();
        self.image_downloads.clear();
        release_memory_soon()
    }

    /// Whether a refresh or a new feed's download is running.
    fn is_syncing(&self) -> bool {
        self.syncs_running > 0
    }

    fn finish_drag(&mut self, target: Option<DropTarget>) {
        if let (Some(feed_id), Some(target)) = (self.dragging_feed, target) {
            self.drop_feed(feed_id, target);
        }
        if let (Some(folder_id), Some(DropTarget::Folder(Some(target_id)))) = (self.dragging_folder, target) {
            self.drop_folder(folder_id, target_id);
        }
        self.dragging_feed = None;
        self.dragging_folder = None;
        self.drag_hover_target = None;
    }

    /// Adds a feed and fetches its stories in the background (reports via
    /// `FeedAdded`). With no `title`, the URL stands in until the first sync
    /// replaces it with the feed's own title.
    fn subscribe(&mut self, url: String, title: Option<String>, folder_id: Option<i64>) -> Task<Message> {
        self.syncs_running += 1;
        let db = self.db.clone();
        let fetcher = self.fetcher.clone();

        Task::perform(
            async move {
                let title = title.unwrap_or_else(|| url.clone());
                let feed_id = db.add_feed(&url, &title, folder_id).map_err(|e| format!("Database error: {}", e))?;

                let summary = fetcher.fetch_and_sync(&db, feed_id).await;
                if let Some(error) = summary.error {
                    return Err(format!("Added '{}', but fetching it failed: {}", title, error));
                }
                Ok((feed_id, url))
            },
            Message::FeedAdded,
        )
    }

    /// Embeds new stories in folders with tags and sorts stories into tags,
    /// in the background (see `sort_stories`). After every refresh, and at
    /// start (the trainer may have put a new model to use).
    fn sort_into_tags(&self) -> Task<Message> {
        let db = self.db.clone();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || sort_stories(&db).map_err(|e| format!("{:#}", e)))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()))
            },
            Message::TagsSorted,
        )
    }

    /// Fetches the given feeds in the background; reports with
    /// `PartialRefreshFinished`. Shares the "syncing" state with Refresh All,
    /// so the two never run at once.
    fn refresh_feeds(&mut self, name: String, feed_ids: Vec<i64>) -> Task<Message> {
        if self.is_syncing() {
            self.status_message =
                Some(("A refresh is already running. Try again when it finishes.".to_string(), true));
            return Task::none();
        }
        if feed_ids.is_empty() {
            return Task::none();
        }
        self.syncs_running += 1;
        let db = self.db.clone();
        let fetcher = self.fetcher.clone();
        Task::perform(
            async move { Ok(fetcher.sync_feeds(&db, feed_ids).await) },
            move |result| Message::PartialRefreshFinished(name.clone(), result),
        )
    }

    /// Marks a story read when it's opened. Updates the counts in memory
    /// instead of reloading everything from the database, which took ~100 ms
    /// per click with a few thousand stories.
    fn mark_opened_story_read(&mut self, article_id: i64) {
        let Some(article) = self.articles.iter_mut().find(|a| a.id == article_id) else {
            return;
        };
        if article.is_read {
            return;
        }
        if let Err(e) = self.db.set_article_read(article_id, true) {
            self.status_message = Some((format!("Failed to mark story read: {}", e), true));
            return;
        }
        article.is_read = true;
        let feed_id = article.feed_id;

        // A tagged story counts in its tag, not its feed and folder
        if let Some(tag_id) = article.tag_id {
            if let Some(tag) = self.tag_views.iter_mut().find(|t| t.id == tag_id) {
                tag.unread_count = (tag.unread_count - 1).max(0);
            }
            return;
        }
        self.stats.2 = (self.stats.2 - 1).max(0);
        if let Some(feed) = self.feeds.iter_mut().find(|f| f.id == feed_id) {
            feed.unread_count = (feed.unread_count - 1).max(0);
            if let Some(folder_id) = feed.folder_id {
                if let Some(folder) = self.folders.iter_mut().find(|f| f.id == folder_id) {
                    folder.unread_count = (folder.unread_count - 1).max(0);
                }
            }
        }
    }

    /// Forgets images that aren't in `blocks` (the newly opened story), and
    /// failed ones so they're retried. Downloads start as images scroll into
    /// view (`LoadStoryImage`), not all at once: a story can have 100+ large
    /// images, ~1.5 GB once decoded.
    fn prune_story_images(&mut self, blocks: &[Block]) {
        let urls: HashSet<&str> = blocks
            .iter()
            .filter_map(|block| match block {
                Block::Image { src } => Some(src.as_str()),
                Block::Text { .. } => None,
            })
            .collect();
        // Keep what this story still uses (e.g. reopening the same story); retry failures
        self.story_images
            .retain(|url, state| urls.contains(url.as_str()) && !matches!(state, ImageState::Failed));
        // Downloads for images no longer shown are cancelled (dropping the
        // handle aborts them), and ones not yet started are forgotten
        self.image_downloads.retain(|url, _| self.story_images.contains_key(url));
        self.image_queue.retain(|url| self.story_images.contains_key(url));
    }

    /// Finds the find bar's query in the open story, starting again from the
    /// first match.
    fn update_find_matches(&mut self) {
        let Some(find) = &mut self.find else { return };
        let mut limit = MAX_FIND_MATCHES;
        find.matches = match &self.reader_body {
            Some((_, blocks)) => blocks
                .iter()
                .filter_map(|block| match block {
                    Block::Text { text, .. } => {
                        let found = find_matches(text, find.query.trim(), limit);
                        limit -= found.len();
                        Some(found)
                    }
                    Block::Image { .. } => None,
                })
                .collect(),
            None => Vec::new(),
        };
        find.current = 0;
    }

    /// Scrolls the story so the current find match is in view.
    fn scroll_to_find_match(&self) -> Task<Message> {
        if self.find.as_ref().is_some_and(|f| f.total() > 0) {
            then_redraw(scroll_into_view(reader_scroll_id(), find_match_id()))
        } else {
            Task::none()
        }
    }

    /// The find bar shown above the story.
    fn find_bar<'a>(&'a self, find: &'a FindState) -> Element<'a, Message> {
        let total = find.total();
        let count = if find.query.trim().is_empty() {
            String::new()
        } else if total == 0 {
            "No matches".to_string()
        } else {
            let more = if total >= MAX_FIND_MATCHES { "+" } else { "" };
            format!("{} of {}{}", find.current + 1, total, more)
        };
        let nav = |label: &'static str, message: Message| {
            button(text(label).size(12))
                .padding([4, 8])
                .style(button::secondary)
                .on_press_maybe((total > 0).then_some(message))
        };
        row![
            text_input("Find in story", &find.query)
                .id(text_input::Id::new(FIND_INPUT_ID))
                .on_input(Message::FindQueryChanged)
                .on_submit(Message::FindNext)
                .size(13)
                .padding(5)
                .width(Length::Fill),
            text(count).size(12).style(dim_text),
            nav("Previous", Message::FindPrevious),
            nav("Next", Message::FindNext),
            button(text("Close").size(12))
                .padding([4, 8])
                .style(button::text)
                .on_press(Message::CloseFind),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into()
    }

    /// The link at the text cursor in story text block `index`, if any.
    fn link_at_cursor(&self, index: usize) -> Option<String> {
        let content = self.reader_texts.get(index)?;
        let (line, column) = content.cursor_position();
        let line_len = content.line(line).map_or(0, |text| text.len());
        self.reader_links.get(index)?.iter().find_map(|link| {
            // The cursor lands before or after the clicked character,
            // whichever half was clicked. Right after a link's last character
            // still counts, unless that's the end of the line (a click in
            // the empty space beyond it).
            let inside = link.line == line
                && link.start <= column
                && (column < link.end || (column == link.end && link.end < line_len));
            inside.then(|| link.url.clone())
        })
    }

    /// Starts queued image downloads, up to `MAX_IMAGE_DOWNLOADS` at once.
    fn start_image_downloads(&mut self) -> Task<Message> {
        let mut started = Vec::new();
        while self.image_downloads.len() < MAX_IMAGE_DOWNLOADS {
            let Some(url) = self.image_queue.pop_front() else { break };
            let fetcher = self.fetcher.clone();
            let (task, handle) = Task::perform(
                {
                    let url = url.clone();
                    async move { fetcher.fetch_image(&url).await }
                },
                {
                    let url = url.clone();
                    move |result| Message::StoryImageLoaded(url.clone(), result)
                },
            )
            .abortable();
            self.image_downloads.insert(url, handle.abort_on_drop());
            started.push(task);
        }
        Task::batch(started)
    }

    /// Keeps the open story's decoded images within `STORY_IMAGE_MEMORY` by
    /// releasing the ones loaded longest ago (never `keep`, the one that just
    /// arrived). Returns whether any were released.
    fn release_story_images_over_budget(&mut self, keep: &str) -> bool {
        let bytes = |width: u32, height: u32| u64::from(width) * u64::from(height) * 4;
        let mut used: u64 = self
            .story_images
            .values()
            .map(|state| match state {
                ImageState::Raster { width, height, .. } => bytes(*width, *height),
                _ => 0,
            })
            .sum();
        let mut released = false;
        while used > STORY_IMAGE_MEMORY {
            let oldest = self
                .story_images
                .iter()
                .filter_map(|(url, state)| match state {
                    ImageState::Raster { order, .. } if url != keep => Some((*order, url.clone())),
                    _ => None,
                })
                .min();
            let Some((_, url)) = oldest else { break };
            if let Some(state) = self.story_images.get_mut(&url) {
                if let ImageState::Raster { width, height, .. } = *state {
                    used -= bytes(width, height);
                    *state = ImageState::Released { width, height };
                    released = true;
                }
            }
        }
        released
    }

    /// The story body: text paragraphs with the story's images in between.
    ///
    /// With `selectable`, text blocks are the read-only editors in
    /// `reader_texts` (one per text block, in order) so they can be copied.
    fn story_body<'a>(&'a self, blocks: &'a [Block], selectable: bool) -> Element<'a, Message> {
        let mut body = column![].spacing(14).width(Length::Fill);
        let mut text_index = 0;
        for block in blocks {
            body = body.push(match block {
                Block::Text { text: body_text, links } => {
                    let index = text_index;
                    text_index += 1;
                    match self.reader_texts.get(index).filter(|_| selectable) {
                        Some(content) => self.selectable_text(index, content, body_text, links),
                        None => text(body_text.clone()).size(14).width(Length::Fill).into(),
                    }
                }
                Block::Image { src } => self.story_image(src),
            });
        }
        body.into()
    }

    /// A story text block that can be selected (drag, double/triple click,
    /// Ctrl+A) and copied (Ctrl+C or right click). Styled to look like plain text.
    fn selectable_text<'a>(
        &'a self,
        index: usize,
        content: &'a text_editor::Content,
        block_text: &'a str,
        block_links: &'a [LinkSpan],
    ) -> Element<'a, Message> {
        let links = self.reader_links.get(index).cloned().unwrap_or_default();
        let editor = text_editor(content)
            .highlight_with::<LinkHighlighter>(links, |_, theme| iced::advanced::text::highlighter::Format {
                color: Some(link_color(theme)),
                font: None,
            })
            .on_action(move |action| Message::ReaderTextAction(index, action))
            // Plain arrows switch stories (Left/Right) and scroll the story
            // (Up/Down) even after clicking into the text; Shift+arrows still
            // extend a selection
            .key_binding(|key_press| match key_press.key.as_ref() {
                iced::keyboard::Key::Named(
                    iced::keyboard::key::Named::ArrowLeft
                    | iced::keyboard::key::Named::ArrowRight
                    | iced::keyboard::key::Named::ArrowUp
                    | iced::keyboard::key::Named::ArrowDown,
                ) if key_press.modifiers.is_empty() => None,
                _ => text_editor::Binding::from_key_press(key_press),
            })
            .size(READER_TEXT_SIZE)
            .padding(0)
            .wrapping(READER_TEXT_WRAPPING)
            .style(|theme: &Theme, _status| {
                let palette = theme.extended_palette();
                text_editor::Style {
                    background: iced::Color::TRANSPARENT.into(),
                    border: iced::Border::default(),
                    icon: palette.background.weak.text,
                    placeholder: palette.background.strong.color,
                    value: palette.background.base.text,
                    selection: palette.primary.weak.color,
                }
            });

        let has_selection = content.selection().is_some();
        let menu = (self.reader_text_menu == Some(index)).then(|| {
            let menu_item = |label: &'static str, message: Option<Message>| {
                button(text(label).size(13))
                    .width(Length::Fill)
                    .padding([5, 10])
                    .style(button::text)
                    .on_press_maybe(message)
            };
            let mut items = column![].spacing(2);
            if let Some(url) = &self.menu_link {
                items = items
                    .push(menu_item("Open link", Some(Message::OpenUrl(url.clone()))))
                    .push(menu_item("Copy link address", Some(Message::CopyLink(url.clone()))))
                    .push(horizontal_rule(1));
            }
            items = items
                .push(menu_item("Copy", has_selection.then_some(Message::CopyReaderSelection(index))))
                .push(menu_item("Select all", Some(Message::SelectAllReaderText(index))));
            menu_card(items, 170.0)
        });

        // The hand pointer over links (the editor itself only has the I-beam),
        // and find highlights
        let mut editor = story_text(editor, block_text, block_links, READER_TEXT_SIZE, READER_TEXT_WRAPPING);
        if let Some(find) = &self.find {
            if let Some(matches) = find.matches.get(index) {
                let current = find
                    .current_location()
                    .and_then(|(block, local)| (block == index).then_some(local));
                editor = editor.matches(matches, current, find_match_id().into());
            }
        }

        context_menu(editor)
            .menu(menu)
            .focus_on_right_press()
            .on_right_press_at(move |position| Message::OpenReaderTextMenu(index, position))
            .on_left_release(Message::ReaderMouseReleased)
            .on_dismiss(Message::CloseReaderTextMenu)
            .into()
    }

    /// One story image, centered. Clicking it opens the full image in the browser.
    fn story_image<'a>(&'a self, src: &str) -> Element<'a, Message> {
        let open = Message::OpenUrl(src.to_string());
        let content: Element<'a, Message> = match self.story_images.get(src) {
            // Shrink-sized: small images stay at their own size, large ones are
            // scaled down to the column width (keeping their proportions)
            Some(ImageState::Raster { handle, .. }) => mouse_area(iced::widget::image(handle.clone()))
                .on_press(open)
                .interaction(mouse::Interaction::Pointer)
                .into(),
            // Released to save memory: same-sized space, reloaded when near
            Some(&ImageState::Released { width, height }) => on_visible(
                image_space(width, height),
                Message::LoadStoryImage(src.to_string()),
                IMAGE_PRELOAD_MARGIN,
            )
            .into(),
            Some(&ImageState::Reloading { width, height }) => image_space(width, height).into(),
            Some(ImageState::Loading) => {
                text("Loading image…").size(11).style(dim_text).into()
            }
            // Automatic loading off: only on request (an image can tell its
            // sender that the story was opened)
            None if !self.load_images => button(text("Show image").size(11))
                .padding([2, 6])
                .style(button::text)
                .on_press(Message::LoadStoryImage(src.to_string()))
                .into(),
            // Not requested yet: ask for it once it's near the visible area
            None => on_visible(
                text("Loading image…").size(11).style(dim_text),
                Message::LoadStoryImage(src.to_string()),
                IMAGE_PRELOAD_MARGIN,
            )
            .into(),
            Some(ImageState::Failed) => button(
                text("Image couldn't be loaded. Open it in the browser").size(11),
            )
            .padding([2, 6])
            .style(button::text)
            .on_press(open)
            .into(),
        };
        container(content).center_x(Length::Fill).into()
    }

    /// The folder a new feed goes into: the selected folder, or the folder of
    /// the selected feed.
    fn default_new_feed_folder(&self) -> Option<i64> {
        match self.active_filter {
            ActiveFilter::Folder(fid) => Some(fid),
            ActiveFilter::Feed(fid) => self.feeds.iter().find(|f| f.id == fid).and_then(|f| f.folder_id),
            _ => None,
        }
    }

    fn folder_choices(&self) -> Vec<FolderChoice> {
        std::iter::once(uncategorized_choice())
            .chain(self.folders.iter().map(|f| FolderChoice { id: Some(f.id), name: f.name.clone() }))
            .collect()
    }

    /// Feed ids in `folder_id` (None = Uncategorized) in display order.
    fn feed_ids_in(&self, folder_id: Option<i64>) -> Vec<i64> {
        self.feeds
            .iter()
            .filter(|f| f.folder_id == folder_id)
            .map(|f| f.id)
            .collect()
    }

    /// The feed subscribed to `url` in `folder_id` (None = Uncategorized),
    /// other than `except`. The same feed may be in several folders, but
    /// only once in each.
    fn feed_in_folder(&self, url: &str, folder_id: Option<i64>, except: Option<i64>) -> Option<&Feed> {
        self.feeds
            .iter()
            .find(|f| f.url == url && f.folder_id == folder_id && Some(f.id) != except)
    }

    fn folder_label(&self, folder_id: Option<i64>) -> String {
        match folder_id {
            Some(id) => self
                .folders
                .iter()
                .find(|f| f.id == id)
                .map(|f| format!("folder '{}'", f.name))
                .unwrap_or_else(|| "folder".to_string()),
            None => "Uncategorized".to_string(),
        }
    }

    /// Saves which folders are collapsed, so they open the same way next time.
    fn save_collapsed_folders(&self) {
        let collapsed: Vec<String> = self
            .folders
            .iter()
            .filter(|f| !self.expanded_folders.contains(&f.id))
            .map(|f| f.id.to_string())
            .collect();
        let _ = self.db.set_setting(COLLAPSED_FOLDERS_SETTING, &collapsed.join(","));
    }

    /// Moves a dragged folder into the place of the folder it was dropped on.
    fn drop_folder(&mut self, folder_id: i64, target_id: i64) {
        if folder_id == target_id {
            return;
        }
        let original: Vec<i64> = self.folders.iter().map(|f| f.id).collect();
        let Some(target_idx) = original.iter().position(|&id| id == target_id) else {
            return;
        };
        let mut order: Vec<i64> = original.iter().copied().filter(|&id| id != folder_id).collect();
        // Same rule as feeds: it lands after the target when moving down, before
        // it when moving up
        order.insert(target_idx.min(order.len()), folder_id);
        if let Err(e) = self.db.order_folders(&order) {
            self.status_message = Some((format!("Failed to move folder: {}", e), true));
        }
        self.reload_data();
    }

    /// Where to draw the insertion line on a folder header, if a dragged
    /// folder is hovering it.
    fn folder_insert_edge(&self, folder_id: i64) -> Option<InsertEdge> {
        let dragged_id = self.dragging_folder?;
        if dragged_id == folder_id || self.drag_hover_target != Some(DropTarget::Folder(Some(folder_id))) {
            return None;
        }
        let from = self.folders.iter().position(|f| f.id == dragged_id)?;
        let to = self.folders.iter().position(|f| f.id == folder_id)?;
        Some(if from < to { InsertEdge::Bottom } else { InsertEdge::Top })
    }

    fn drop_feed(&mut self, feed_id: i64, target: DropTarget) {
        let Some(dragged) = self.feeds.iter().find(|f| f.id == feed_id) else {
            return;
        };
        let source_folder = dragged.folder_id;
        let feed_title = dragged.title.clone();

        // A folder holds each URL once (a copy of the feed may be elsewhere)
        let dest = match target {
            DropTarget::Folder(dest) => Some(dest),
            DropTarget::Feed(target_id) => self.feeds.iter().find(|f| f.id == target_id).map(|f| f.folder_id),
        };
        if let Some(dest) = dest.filter(|&dest| dest != source_folder) {
            if self.feed_in_folder(&dragged.url, dest, Some(feed_id)).is_some() {
                self.status_message = Some((
                    format!("Couldn't move '{}': {} already has a copy of it.", feed_title, self.folder_label(dest)),
                    true,
                ));
                return;
            }
        }

        let (dest_folder, result) = match target {
            DropTarget::Folder(dest) => {
                if dest == source_folder {
                    return; // dropped back on its own folder: nothing to do
                }
                (dest, self.db.set_feed_folder(feed_id, dest))
            }
            DropTarget::Feed(target_id) => {
                if target_id == feed_id {
                    return;
                }
                let Some(dest) = self.feeds.iter().find(|f| f.id == target_id).map(|f| f.folder_id)
                else {
                    return;
                };
                let original = self.feed_ids_in(dest);
                let Some(target_idx) = original.iter().position(|&id| id == target_id) else {
                    return;
                };
                let mut order: Vec<i64> = original.iter().copied().filter(|&id| id != feed_id).collect();
                // Inserting at the target's original index makes the dragged feed take
                // the target's place: it lands after the target when moving down
                // within a folder, and before it when moving up or coming from elsewhere.
                order.insert(target_idx.min(order.len()), feed_id);
                (dest, self.db.place_feeds(dest, &order))
            }
        };

        match result {
            Ok(()) => {
                // Reordering within a folder is self-evident; only announce moves
                if dest_folder != source_folder {
                    self.status_message = Some((
                        format!("Moved '{}' into {}", feed_title, self.folder_label(dest_folder)),
                        false,
                    ));
                }
            }
            Err(e) => {
                self.status_message = Some((format!("Failed to move '{}': {}", feed_title, e), true));
            }
        }
        self.reload_data();
    }

    /// Where to draw the insertion line on `feed`'s row, if a drag is hovering it.
    fn insert_edge_for(&self, feed: &Feed) -> Option<InsertEdge> {
        let dragged_id = self.dragging_feed?;
        if dragged_id == feed.id || self.drag_hover_target != Some(DropTarget::Feed(feed.id)) {
            return None;
        }
        let dragged = self.feeds.iter().find(|f| f.id == dragged_id)?;
        if dragged.folder_id == feed.folder_id {
            let ids = self.feed_ids_in(feed.folder_id);
            let from = ids.iter().position(|&id| id == dragged_id)?;
            let to = ids.iter().position(|&id| id == feed.id)?;
            if from < to {
                return Some(InsertEdge::Bottom);
            }
        }
        Some(InsertEdge::Top)
    }

    /// One feed row in the sidebar tree. While a drag is in progress, every row
    /// other than the dragged one is a drop target for reordering.
    fn feed_row<'a>(&'a self, feed: &'a Feed, indented: bool) -> Element<'a, Message> {
        let is_dragging = self.dragging_feed.is_some();
        let is_feed_active = self.active_filter == ActiveFilter::Feed(feed.id);
        let is_this_feed_dragged = self.dragging_feed == Some(feed.id);

        let feed_unread = if feed.unread_count > 0 {
            format!("{}", feed.unread_count)
        } else {
            String::new()
        };

        // Drag grip handle
        let grip_btn = mouse_area(
            container(grip_icon(is_this_feed_dragged))
                .padding([4, 6])
                .style(if is_this_feed_dragged {
                    container::bordered_box
                } else {
                    container::transparent
                }),
        )
        .on_press(Message::DragFeedStarted(feed.id))
        .interaction(if is_this_feed_dragged {
            mouse::Interaction::Grabbing
        } else {
            mouse::Interaction::Grab
        });

        let renaming_title = self
            .renaming_feed
            .as_ref()
            .filter(|(id, _)| *id == feed.id)
            .map(|(_, title)| title);

        let feed_btn: Element<'a, Message> = if let Some(title) = renaming_title {
            // In-place rename: Enter saves, Esc cancels
            // on_escape: the focused input would otherwise swallow Esc
            on_escape(
                text_input("Feed name", title)
                    .id(text_input::Id::new(RENAME_FEED_INPUT_ID))
                    .on_input(Message::RenameFeedInputChanged)
                    .on_submit(Message::SubmitRenameFeed)
                    .size(12)
                    .padding([2, 6])
                    .width(Length::Fill),
                Message::CancelRenameFeed,
            )
            .into()
        } else {
            button(
            row![
                text(&feed.title).size(12).width(Length::Fill),
                if !feed_unread.is_empty() {
                    text(feed_unread).size(11).style(text::primary)
                } else {
                    text("")
                },
            ]
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .padding([3, 6])
        .style(if is_this_feed_dragged {
            button::secondary
        } else if is_feed_active {
            button::primary
        } else {
            button::text
        })
        .on_press(Message::SelectFilter(ActiveFilter::Feed(feed.id)))
        .into()
        };

        let feed_row = row![
            Space::with_width(if indented { 12 } else { 0 }),
            Element::from(grip_btn),
            feed_btn,
        ]
        .spacing(2)
        .align_y(Alignment::Center);

        // Insertion line drawn as an overlay layer: `stack` takes its size from the
        // row alone, so showing the line never shifts anything.
        let overlay: Element<'a, Message> = match self.insert_edge_for(feed) {
            Some(edge) => container(
                container(Space::new(Length::Fill, Length::Fixed(2.0))).style(|theme: &Theme| {
                    container::Style {
                        background: Some(theme.extended_palette().primary.strong.color.into()),
                        ..Default::default()
                    }
                }),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(iced::Padding::ZERO.left(if indented { 12 } else { 0 }))
            .align_y(match edge {
                InsertEdge::Top => iced::alignment::Vertical::Top,
                InsertEdge::Bottom => iced::alignment::Vertical::Bottom,
            })
            .into(),
            None => Space::new(Length::Shrink, Length::Shrink).into(),
        };

        let mut drop_area = mouse_area(stack![feed_row, overlay].width(Length::Fill));
        if is_dragging && !is_this_feed_dragged {
            let target = DropTarget::Feed(feed.id);
            drop_area = drop_area
                .on_enter(Message::DragOverTarget(target))
                .on_exit(Message::DragLeaveTarget(target))
                .on_release(Message::DropOnTarget(target))
                .interaction(mouse::Interaction::Grabbing);
        }

        let menu = self
            .feed_menu
            .filter(|m| m.feed_id == feed.id && !is_dragging)
            .map(|m| self.feed_menu_view(feed, m.page));

        let mut row_with_menu = context_menu(drop_area)
            .menu(menu)
            .on_dismiss(Message::CloseFeedMenu)
            .on_escape(Message::EscapePressed);
        if !is_dragging {
            row_with_menu = row_with_menu.on_right_press(Message::OpenFeedMenu(feed.id));
        }
        row_with_menu.into()
    }

    /// Modal "Edit feed" dialog, drawn over a dimmed backdrop.
    fn edit_feed_dialog_view<'a>(&'a self, dialog: &'a EditFeedDialog) -> Element<'a, Message> {
        let url_changed = self
            .feeds
            .iter()
            .find(|f| f.id == dialog.feed_id)
            .is_some_and(|f| f.url != dialog.url.trim());

        let mut form = column![
            text("Edit feed").size(16),
            column![
                text("Name").size(12).style(dim_text),
                text_input("Feed name", &dialog.title)
                    .id(text_input::Id::new(EDIT_FEED_TITLE_INPUT_ID))
                    .on_input(Message::EditFeedTitleChanged)
                    .on_submit(Message::SaveEditFeed)
                    .size(13)
                    .padding(6),
            ]
            .spacing(4),
            column![
                text("Feed URL").size(12).style(dim_text),
                text_input("https://example.com/feed.xml", &dialog.url)
                    .on_input(Message::EditFeedUrlChanged)
                    .on_submit(Message::SaveEditFeed)
                    .size(13)
                    .padding(6),
            ]
            .spacing(4),
        ]
        .spacing(12);

        // One message line with a fixed height (always present, possibly empty), so
        // errors or the URL note never push the buttons around.
        let message: Element<'a, Message> = if let Some(error) = &dialog.error {
            text(error).size(12).style(text::danger).into()
        } else if url_changed {
            text("Archived stories are kept. The new URL is fetched on the next refresh.")
                .size(11)
                .style(dim_text)
                .into()
        } else {
            Space::with_height(0).into()
        };
        form = form.push(container(message).height(Length::Fixed(30.0)));

        form = form.push(
            row![
                horizontal_space(),
                button(text("Cancel").size(13))
                    .padding([5, 12])
                    .style(button::text)
                    .on_press(Message::CancelEditFeed),
                button(text("Save").size(13))
                    .padding([5, 14])
                    .style(button::primary)
                    .on_press(Message::SaveEditFeed),
            ]
            .spacing(8),
        );

        modal(form, Message::CancelEditFeed)
    }

    /// The Settings window: import/export feeds as OPML, clear archived stories
    /// (asks for confirmation first, inside the same window).
    fn settings_view<'a>(&'a self, settings: &'a SettingsState) -> Element<'a, Message> {
        let plural = |n: i64, one: &str, many: &str| {
            format!("{} {}", n, if n == 1 { one } else { many })
        };

        // Import from OPML
        let mut import_section = column![row![
            column![
                text("Import from OPML").size(14),
                text("Add feeds and folders exported from another reader. Feeds you already have are left as they are.")
                    .size(12)
                    .style(dim_text),
            ]
            .spacing(2)
            .width(Length::Fill),
            button(text("Import…").size(13))
                .padding([5, 12])
                .style(button::secondary)
                .on_press_maybe((!settings.choosing_file).then_some(Message::ImportOpml)),
        ]
        .spacing(12)
        .align_y(Alignment::Center)]
        .spacing(6);
        if let Some((message, is_error)) = &settings.import_result {
            import_section = import_section.push(
                text(message)
                    .size(12)
                    .style(if *is_error { text::danger } else { text::success }),
            );
        }

        // Automatic refresh
        let mut interval_choices: Vec<RefreshInterval> =
            AUTO_REFRESH_CHOICES.iter().copied().map(RefreshInterval).collect();
        if !AUTO_REFRESH_CHOICES.contains(&self.auto_refresh_minutes) {
            interval_choices.push(RefreshInterval(self.auto_refresh_minutes));
            interval_choices.sort_by_key(|i| i.0);
        }
        let refresh_section = column![
            text("Automatic refresh").size(14),
            row![
                checkbox("Refresh all feeds every", self.auto_refresh)
                    .on_toggle(Message::SetAutoRefresh)
                    .size(14)
                    .text_size(12),
                pick_list(
                    interval_choices,
                    Some(RefreshInterval(self.auto_refresh_minutes)),
                    Message::SetAutoRefreshInterval,
                )
                .text_size(12)
                .padding([3, 8]),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            text("Feeds are also refreshed when the app starts.")
                .size(12)
                .style(dim_text),
        ]
        .spacing(6);

        // Appearance: two buttons, the current one highlighted
        let theme_button = |label: &'static str, light: bool| {
            button(text(label).size(12))
                .padding([4, 14])
                .style(if self.light_mode == light { button::primary } else { button::secondary })
                .on_press(Message::SetLightMode(light))
        };
        let appearance_section = column![
            text("Appearance").size(14),
            row![theme_button("Dark", false), theme_button("Light", true)].spacing(6),
        ]
        .spacing(6);

        // Images
        let images_section = column![
            text("Images").size(14),
            checkbox("Load images in stories automatically", self.load_images)
                .on_toggle(Message::SetLoadImages)
                .size(14)
                .text_size(12),
            text("Loading an image can let the sender see that you opened the story. When this is off, each image has a button to load it.")
                .size(12)
                .style(dim_text),
        ]
        .spacing(6);

        // Opening links: the default browser or a Firefox profile. A chosen
        // profile that's gone stays listed, so the choice still shows.
        let mut link_choices = vec![LinkOpener::DefaultBrowser];
        link_choices.extend(settings.firefox_profiles.iter().cloned().map(LinkOpener::Firefox));
        let current = match &self.link_profile {
            None => LinkOpener::DefaultBrowser,
            Some(dir) => settings
                .firefox_profiles
                .iter()
                .find(|p| &p.dir == dir)
                .cloned()
                .map(LinkOpener::Firefox)
                .unwrap_or_else(|| {
                    let missing = LinkOpener::Firefox(FirefoxProfile {
                        name: format!("{} (not found)", dir.file_name().unwrap_or_default().to_string_lossy()),
                        dir: dir.clone(),
                    });
                    link_choices.push(missing.clone());
                    missing
                }),
        };
        let links_section = column![
            text("Opening links").size(14),
            row![
                text("Open links in").size(12),
                pick_list(link_choices, Some(current), Message::SetLinkOpener)
                    .text_size(12)
                    .padding([3, 8]),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            text(if settings.firefox_profiles.is_empty() {
                "No Firefox profiles were found, so links open in your default browser."
            } else {
                "Choosing a Firefox profile opens links there without Firefox asking which profile to use. If it can't, they open in your default browser."
            })
            .size(12)
            .style(dim_text),
        ]
        .spacing(6);

        // System tray
        let tray_section = column![
            text("System tray").size(14),
            // Shown as it actually behaves: without a tray, closing quits
            // whatever the saved choice
            checkbox("Keep running in the system tray when the window is closed", self.tray && self.keep_in_tray)
                .on_toggle_maybe(self.tray.then_some(Message::SetKeepInTray))
                .size(14)
                .text_size(12),
            text(if self.tray {
                "Feeds keep refreshing in the background. Click the tray icon to open the window again; quit from its menu, or with Ctrl+Q."
            } else {
                "This desktop doesn't have a system tray, so closing the window quits Shreader."
            })
            .size(12)
            .style(dim_text),
        ]
        .spacing(6);

        // Notifications
        let notifications_section = column![
            text("Notifications").size(14),
            checkbox("Show notifications", self.notifications)
                .on_toggle(Message::SetNotifications)
                .size(14)
                .text_size(12),
            text("Messages in the corner of the window, after refreshes and other actions. When this is off, none appear, including ones about problems.")
                .size(12)
                .style(dim_text),
        ]
        .spacing(6);

        // Export to OPML
        let mut export_section = column![row![
            column![
                text("Export to OPML").size(14),
                text("Save your feeds and folders to a file, as a backup or to use in another reader. Stories aren't included.")
                    .size(12)
                    .style(dim_text),
            ]
            .spacing(2)
            .width(Length::Fill),
            button(text("Export…").size(13))
                .padding([5, 12])
                .style(button::secondary)
                .on_press_maybe(
                    (!settings.choosing_file && !self.feeds.is_empty()).then_some(Message::ExportOpml)
                ),
        ]
        .spacing(12)
        .align_y(Alignment::Center)]
        .spacing(6);
        if let Some((message, is_error)) = &settings.export_result {
            export_section = export_section.push(
                text(message)
                    .size(12)
                    .style(if *is_error { text::danger } else { text::success }),
            );
        }

        // Archive size, read fresh on each redraw: two file-size lookups, so
        // it's current after a refresh or a clear without any bookkeeping
        let archive_size = text(format!(
            "Archive size: {} · {}",
            format_size(self.db.disk_size()),
            plural(self.stats.1, "story", "stories"),
        ))
        .size(12);

        // Clear archived stories
        let clear_section: Element<'a, Message> = if let Some((to_delete, starred)) = settings.confirm_clear {
            let mut details = String::new();
            if settings.keep_starred && starred > 0 {
                details += &format!("Your {} will be kept. ", plural(starred, "starred story", "starred stories"));
            }
            details += "Feeds and folders stay. Stories your feeds still list will download again on the next refresh. This can't be undone.";
            column![
                text(format!("Delete {}?", plural(to_delete, "archived story", "archived stories"))).size(14),
                text(details).size(12).style(dim_text),
                row![
                    horizontal_space(),
                    button(text("Cancel").size(13))
                        .padding([5, 12])
                        .style(button::text)
                        .on_press(Message::CancelClearStories),
                    button(text("Delete stories").size(13))
                        .padding([5, 12])
                        .style(button::danger)
                        .on_press_maybe((!self.is_syncing() && to_delete > 0).then_some(Message::ClearStories)),
                ]
                .spacing(8),
            ]
            .spacing(8)
            .into()
        } else {
            column![
                row![
                    column![
                        text("Clear archived stories").size(14),
                        text("Delete stored stories. Your feeds and folders are kept.")
                            .size(12)
                            .style(dim_text),
                        archive_size,
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    button(text("Clear…").size(13))
                        .padding([5, 12])
                        .style(button::danger)
                        .on_press_maybe((!self.is_syncing()).then_some(Message::AskClearStories)),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
                checkbox("Keep starred stories", settings.keep_starred)
                    .on_toggle(Message::SetKeepStarred)
                    .size(14)
                    .text_size(12),
            ]
            .spacing(8)
            .into()
        };

        let note: Element<'a, Message> = if self.is_syncing() {
            text("Wait for the current refresh to finish before clearing stories.")
                .size(11)
                .style(dim_text)
                .into()
        } else {
            Space::with_height(0).into()
        };

        // The sections scroll when the window is too short to show them all
        let sections = scrollable(
            column![
                appearance_section,
                horizontal_rule(1),
                refresh_section,
                horizontal_rule(1),
                images_section,
                horizontal_rule(1),
                links_section,
                horizontal_rule(1),
                notifications_section,
                horizontal_rule(1),
                tray_section,
                horizontal_rule(1),
                import_section,
                horizontal_rule(1),
                export_section,
                horizontal_rule(1),
                clear_section,
                note,
            ]
            .spacing(12),
        )
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new().width(6).scroller_width(6).spacing(6),
        ));

        // Close sits beside the title: the sections come last, so they get
        // whatever height is left and scroll if it isn't enough
        let form = column![
            row![
                text("Settings").size(16),
                horizontal_space(),
                button(text("Close").size(13))
                    .padding([5, 14])
                    .style(button::secondary)
                    .on_press(Message::CloseSettings),
            ]
            .align_y(Alignment::Center),
            horizontal_rule(1),
            sections,
        ]
        .spacing(12);

        // Esc steps back out of the confirmation first, then closes
        modal(
            form,
            if settings.confirm_clear.is_some() {
                Message::CancelClearStories
            } else {
                Message::CloseSettings
            },
        )
    }

    /// Modal "Add feed" dialog. The name fills in from the feed once the URL
    /// has been looked up, and stays editable.
    fn add_feed_dialog_view<'a>(&'a self, dialog: &'a AddFeedDialog) -> Element<'a, Message> {
        let lookup_note: Element<'a, Message> = match &dialog.lookup {
            FeedLookup::Idle => Space::with_height(0).into(),
            FeedLookup::Pending => text("Looking up feed…").size(11).style(dim_text).into(),
            FeedLookup::Found { story_count, from_page } => text({
                let stories = match story_count {
                    0 => "no stories right now".to_string(),
                    1 => "1 story".to_string(),
                    n => format!("{} stories", n),
                };
                match (from_page, dialog.found.len()) {
                    (false, _) => format!("Found the feed ({}).", stories),
                    (true, 0 | 1) => format!("That's a web page. Found its feed ({}).", stories),
                    (true, n) => format!("That's a web page with {} feeds. Choose one below.", n),
                }
            })
            .size(11)
            .style(text::success)
            .into(),
            FeedLookup::Failed(reason) => text(format!("{} You can still add it.", reason))
                .size(11)
                .style(text::danger)
                .into(),
        };

        // Already subscribed: a second copy can go in another folder
        let url = normalize_feed_url(&dialog.url);
        let copies: Vec<&Feed> = url.as_ref().map_or(Vec::new(), |url| self.feeds.iter().filter(|f| &f.url == url).collect());
        let in_chosen = copies.iter().any(|f| f.folder_id == dialog.folder.id);
        let error: Element<'a, Message> = match &dialog.error {
            Some(error) => text(error).size(12).style(text::danger).into(),
            None if in_chosen => text(format!(
                "Already in {}. Choose another folder to add a second copy.",
                self.folder_label(dialog.folder.id)
            ))
            .size(12)
            .style(text::danger)
            .into(),
            None if !copies.is_empty() => {
                let places: Vec<String> = copies.iter().map(|f| self.folder_label(f.folder_id)).collect();
                text(format!(
                    "Already in {}. This adds a second copy, with its own stories.",
                    places.join(", ")
                ))
                .size(12)
                .style(dim_text)
                .into()
            }
            None => Space::with_height(0).into(),
        };

        let form = column![
            text("Add feed").size(16),
            column![
                text("Feed URL").size(12).style(dim_text),
                text_input("https://example.com/feed.xml", &dialog.url)
                    .id(text_input::Id::new(ADD_FEED_URL_INPUT_ID))
                    .on_input(Message::AddFeedUrlChanged)
                    .on_submit(Message::SubmitAddFeed)
                    .size(13)
                    .padding(6),
                // Fixed height so the note appearing doesn't move the fields below
                container(lookup_note).height(Length::Fixed(16.0)),
            ]
            .spacing(4)
            // The feeds found on a web page, when there's a choice
            .push_maybe((dialog.found.len() > 1).then(|| {
                let chosen = dialog.found.iter().find(|f| f.url == dialog.url).cloned();
                pick_list(dialog.found.clone(), chosen, Message::AddFeedChooseFound)
                    .text_size(12)
                    .padding(6)
                    .width(Length::Fill)
            })),
            column![
                text("Name").size(12).style(dim_text),
                text_input(
                    if dialog.lookup == FeedLookup::Pending {
                        "Filling in from the feed…"
                    } else {
                        "Filled in from the feed"
                    },
                    &dialog.name,
                )
                .on_input(Message::AddFeedNameChanged)
                .on_submit(Message::SubmitAddFeed)
                .size(13)
                .padding(6),
            ]
            .spacing(4),
            column![
                text("Folder").size(12).style(dim_text),
                pick_list(
                    self.folder_choices(),
                    Some(dialog.folder.clone()),
                    Message::AddFeedFolderSelected,
                )
                .text_size(13)
                .padding(6)
                .width(Length::Fill),
            ]
            .spacing(4),
            container(error).height(Length::Fixed(20.0)),
            row![
                horizontal_space(),
                button(text("Cancel").size(13))
                    .padding([5, 12])
                    .style(button::text)
                    .on_press(Message::CancelAddFeed),
                button(text("Add feed").size(13))
                    .padding([5, 14])
                    .style(button::primary)
                    .on_press_maybe(
                        (!dialog.url.trim().is_empty() && !in_chosen).then_some(Message::SubmitAddFeed),
                    ),
            ]
            .spacing(8),
        ]
        .spacing(12);

        modal(form, Message::CancelAddFeed)
    }

    /// Contents of a feed's right-click menu.
    fn feed_menu_view<'a>(&'a self, feed: &'a Feed, page: FeedMenuPage) -> Element<'a, Message> {
        let menu_item = |label: String, message: Option<Message>| {
            button(text(label).size(13))
                .width(Length::Fill)
                .padding([5, 10])
                .style(button::text)
                .on_press_maybe(message)
        };

        let body: Element<'a, Message> = if page == FeedMenuPage::MoveTo {
            // Destination list; the feed's current location is labelled and disabled
            let destination = |label: String, folder_id: Option<i64>| {
                let is_current = feed.folder_id == folder_id;
                menu_item(
                    // (No ✓ glyph: the default font doesn't have it)
                    if is_current { format!("{} (current)", label) } else { label },
                    (!is_current).then_some(Message::MoveFeedTo(feed.id, folder_id)),
                )
            };
            let mut destinations = column![destination("Uncategorized".to_string(), None)];
            for folder in &self.folders {
                destinations = destinations.push(destination(folder.name.clone(), Some(folder.id)));
            }
            column![
                menu_item("← Back".to_string(), Some(Message::FeedMenuBack(feed.id))),
                horizontal_rule(1),
                container(scrollable(destinations)).max_height(320),
            ]
            .spacing(2)
            .into()
        } else if page == FeedMenuPage::ConfirmDelete {
            column![
                text(format!("Delete '{}'?", feed.title)).size(13),
                text(match feed.total_count {
                    0 => "It has no archived stories.".to_string(),
                    1 => "Its 1 archived story will be permanently deleted too.".to_string(),
                    n => format!("Its {} archived stories will be permanently deleted too.", n),
                })
                .size(11)
                .style(dim_text),
                row![
                    horizontal_space(),
                    button(text("Cancel").size(12))
                        .padding([4, 10])
                        .style(button::text)
                        .on_press(Message::CloseFeedMenu),
                    button(text("Delete").size(12))
                        .padding([4, 10])
                        .style(button::danger)
                        .on_press(Message::DeleteFeed(feed.id)),
                ]
                .spacing(6),
            ]
            .spacing(8)
            .padding(8)
            .into()
        } else {
            column![
                menu_item(
                    "Refresh".to_string(),
                    (!self.is_syncing()).then_some(Message::RefreshFeed(feed.id)),
                ),
                menu_item(
                    "Mark as read".to_string(),
                    (feed.unread_count > 0).then_some(Message::SetFeedRead(feed.id, true)),
                ),
                menu_item(
                    "Mark as unread".to_string(),
                    (feed.unread_count < feed.total_count)
                        .then_some(Message::SetFeedRead(feed.id, false)),
                ),
                horizontal_rule(1),
                menu_item("Rename".to_string(), Some(Message::StartRenameFeed(feed.id))),
                menu_item("Edit feed…".to_string(), Some(Message::OpenEditFeed(feed.id))),
                menu_item("Move to…".to_string(), Some(Message::ShowMoveToMenu(feed.id))),
                horizontal_rule(1),
                menu_item("Delete…".to_string(), Some(Message::AskDeleteFeed(feed.id))),
            ]
            .spacing(2)
            .into()
        };

        menu_card(
            body,
            match page {
                FeedMenuPage::Main => 160.0,
                FeedMenuPage::MoveTo => 220.0,
                FeedMenuPage::ConfirmDelete => 260.0,
            },
        )
    }

    /// Contents of a tag's right-click menu. Deleting asks whether to keep
    /// the answers and model (`confirm_delete`: how many answers there are).
    fn tag_menu_view<'a>(&'a self, tag: &'a TagView, confirm_delete: Option<i64>) -> Element<'a, Message> {
        if let Some(answers) = confirm_delete {
            let answers_text = match answers {
                0 => "You haven't answered about any stories for it yet.".to_string(),
                1 => "You've answered about 1 story for it, in the trainer or here.".to_string(),
                n => format!("You've answered about {} stories for it, in the trainer or here.", n),
            };
            let body = column![
                text(format!("Delete the {} tag?", tag.name)).size(13),
                text(format!("Its {} stories go back to their folders. No stories are deleted.", tag.total_count))
                    .size(11)
                    .style(dim_text),
                text(answers_text).size(11).style(dim_text),
                button(
                    column![
                        text("Delete the tag, keep its answers and model").size(12),
                        text(format!("Making a tag called {} in the trainer brings them back", tag.name)).size(11),
                    ]
                    .spacing(2),
                )
                .width(Length::Fill)
                .padding([6, 10])
                .style(button::secondary)
                .on_press(Message::DeleteTag { tag_id: tag.id, keep_training: true }),
                button(
                    column![
                        text("Delete the tag, its answers and its model").size(12),
                        text("For good: a new tag would start from nothing").size(11),
                    ]
                    .spacing(2),
                )
                .width(Length::Fill)
                .padding([6, 10])
                .style(button::danger)
                .on_press(Message::DeleteTag { tag_id: tag.id, keep_training: false }),
                row![
                    horizontal_space(),
                    button(text("Cancel").size(12))
                        .padding([4, 10])
                        .style(button::text)
                        .on_press(Message::CloseTagMenu),
                ],
            ]
            .spacing(8)
            .padding(8);
            return menu_card(body, 300.0);
        }
        let body = column![
            button(text("Mark as read").size(13))
                .width(Length::Fill)
                .padding([5, 10])
                .style(button::text)
                .on_press_maybe((tag.unread_count > 0).then_some(Message::SetTagRead(tag.id))),
            horizontal_rule(1),
            button(text("Delete…").size(13))
                .width(Length::Fill)
                .padding([5, 10])
                .style(button::text)
                .on_press(Message::AskDeleteTag(tag.id)),
        ]
        .spacing(2);
        menu_card(body, 160.0)
    }

    /// Contents of a folder's right-click menu.
    fn folder_menu_view<'a>(&'a self, folder: &'a Folder, confirm_delete: bool) -> Element<'a, Message> {
        if confirm_delete {
            let body = column![
                text(format!("Delete folder '{}'?", folder.name)).size(13),
                text(match folder.feed_count {
                    0 => "The folder is empty.".to_string(),
                    1 => "Its feed will move to Uncategorized. No feeds or stories are deleted."
                        .to_string(),
                    n => format!(
                        "Its {} feeds will move to Uncategorized. No feeds or stories are deleted.",
                        n
                    ),
                })
                .size(11)
                .style(dim_text),
                row![
                    horizontal_space(),
                    button(text("Cancel").size(12))
                        .padding([4, 10])
                        .style(button::text)
                        .on_press(Message::CloseFolderMenu),
                    button(text("Delete").size(12))
                        .padding([4, 10])
                        .style(button::danger)
                        .on_press(Message::DeleteFolder(folder.id)),
                ]
                .spacing(6),
            ]
            .spacing(8)
            .padding(8);
            return menu_card(body, 260.0);
        }

        // A `None` message shows the item disabled
        let menu_item = |label: &'static str, message: Option<Message>| {
            button(text(label).size(13))
                .width(Length::Fill)
                .padding([5, 10])
                .style(button::text)
                .on_press_maybe(message)
        };
        let body = column![
            menu_item(
                "Refresh",
                (!self.is_syncing() && folder.feed_count > 0)
                    .then_some(Message::RefreshFolder(folder.id)),
            ),
            menu_item(
                "Mark as read",
                (folder.unread_count > 0).then_some(Message::SetFolderRead(folder.id, true)),
            ),
            menu_item(
                "Mark as unread",
                (folder.unread_count < folder.total_count)
                    .then_some(Message::SetFolderRead(folder.id, false)),
            ),
            horizontal_rule(1),
            menu_item("Rename", Some(Message::StartRenameFolder(folder.id))),
            horizontal_rule(1),
            menu_item("Delete…", Some(Message::AskDeleteFolder(folder.id))),
        ]
        .spacing(2);
        menu_card(body, 160.0)
    }

    pub fn view(&self, _window: iced::window::Id) -> Element<'_, Message> {
        let sidebar = self.view_sidebar();
        let article_list = self.view_article_list();
        let reader_view = self.view_reader();

        let content = row![
            sidebar,
            vertical_rule(1),
            split(article_list, reader_view, self.article_list_width, Message::ArticleListResized)
                .min_widths(ARTICLE_LIST_MIN_WIDTH, READER_MIN_WIDTH)
                .on_resize_end(Message::ArticleListResizeEnded),
        ]
        .width(Length::Fill)
        .height(Length::Fill);

        // Left/Right arrows step through the story list, Up/Down scroll the
        // open story. Only keys nothing else used: a focused search or rename
        // field keeps its arrows.
        let content = on_key_press(content, move |key, modifiers| {
            use iced::keyboard::key::Named;
            match key.as_ref() {
                // Ctrl+F: find in the story
                iced::keyboard::Key::Character(c) if modifiers.command() && c.eq_ignore_ascii_case("f") => {
                    return Some(Message::OpenFind);
                }
                // Ctrl+Q: quit, even when closing the window wouldn't
                iced::keyboard::Key::Character(c) if modifiers.command() && c.eq_ignore_ascii_case("q") => {
                    return Some(Message::Quit);
                }
                _ => {}
            }
            if !modifiers.is_empty() {
                return None;
            }
            match key.as_ref() {
                iced::keyboard::Key::Named(Named::ArrowLeft) => Some(Message::SelectAdjacentStory(false)),
                iced::keyboard::Key::Named(Named::ArrowRight) => Some(Message::SelectAdjacentStory(true)),
                iced::keyboard::Key::Named(Named::ArrowUp) => Some(Message::ScrollReader(-READER_ARROW_STEP)),
                iced::keyboard::Key::Named(Named::ArrowDown) => Some(Message::ScrollReader(READER_ARROW_STEP)),
                _ => None,
            }
        })
        // The window's close button: the app decides between the tray and quitting
        .on_close_request(Message::WindowCloseRequested);

        let mut layers: Vec<Element<'_, Message>> = vec![content.into()];

        // Status messages float as a toast over the bottom-right corner instead of
        // being a banner above the content: a banner pushes the whole layout down
        // whenever it appears or is dismissed (e.g. a sync finishing mid-drag).
        if let Some((ref msg, is_error)) = self.status_message {
            let toast = container(
                row![
                    text(msg.clone())
                        .size(13)
                        .width(Length::Fill)
                        .style(if is_error { text::danger } else { text::default }),
                    button(text("Dismiss").size(12))
                        .padding([2, 8])
                        .on_press(Message::DismissStatus),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            )
            .padding([8, 12])
            .max_width(460)
            // Dark like the story cards: red error text is hard to read on
            // the grey of `bordered_box`
            .style(|theme: &Theme| {
                let palette = theme.extended_palette();
                container::Style {
                    background: Some(palette.background.base.color.into()),
                    border: iced::Border {
                        color: palette.background.strong.color,
                        width: 1.0,
                        radius: 4.0.into(),
                    },
                    ..container::Style::default()
                }
            });

            layers.push(
                container(toast)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(iced::alignment::Horizontal::Right)
                    .align_y(iced::alignment::Vertical::Bottom)
                    .padding(12)
                    .into(),
            );
        }

        // If dragging, render floating preview badge that follows the mouse cursor!
        if let Some(dialog) = &self.editing_feed {
            layers.push(self.edit_feed_dialog_view(dialog));
        }
        if let Some(dialog) = &self.add_feed {
            layers.push(self.add_feed_dialog_view(dialog));
        }
        if let Some(settings) = &self.settings {
            layers.push(self.settings_view(settings));
        }

        let dragged = if let Some(feed_id) = self.dragging_feed {
            let title = self
                .feeds
                .iter()
                .find(|f| f.id == feed_id)
                .map(|f| f.title.as_str())
                .unwrap_or("Feed");
            Some((title, "Drop on a folder to move, or on a feed to reorder"))
        } else if let Some(folder_id) = self.dragging_folder {
            let name = self
                .folders
                .iter()
                .find(|f| f.id == folder_id)
                .map(|f| f.name.as_str())
                .unwrap_or("Folder");
            Some((name, "Drop on another folder to put it there"))
        } else {
            None
        };
        if let Some((feed_title, hint)) = dragged {

            let floating_badge = container(
                row![
                    grip_icon(true),
                    column![
                        text(format!("Dragging: {}", feed_title)).size(13).style(text::primary),
                        text(hint)
                            .size(11)
                            .style(dim_text),
                    ]
                    .spacing(2),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([8, 14])
            .style(container::bordered_box);

            // Offset from the cursor so the badge doesn't cover the drop target being hovered
            let floating_layer: Element<'_, Message> =
                follow_cursor(floating_badge, Vector::new(15.0, -12.0))
                    .on_release(Message::DragFeedDropped)
                    .into();

            layers.push(floating_layer);
        }

        stack(layers)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn view_sidebar(&self) -> Element<'_, Message> {
        // App Header
        let title_bar = row![
            column![
                text("Shreader RSS Reader").size(18),
                text("Permanent SQL Archive")
                    .size(11)
                    .style(dim_text),
            ]
            .spacing(2),
            horizontal_space(),
            button(icon(Icon::Settings, 18.0, Tint::Text))
                .padding(6)
                .style(button::text)
                .on_press(Message::OpenSettings),
        ]
        .align_y(Alignment::Center);

        // Refresh Button
        let refresh_label: Element<'_, Message> = if self.is_syncing() {
            row![spinner(Icon::Refresh, 13.0, Tint::OnPrimary), text("Syncing Feeds...").size(13)]
                .spacing(6)
                .align_y(Alignment::Center)
                .into()
        } else {
            row![icon(Icon::Refresh, 13.0, Tint::OnPrimary), text("Refresh All Feeds").size(13)]
                .spacing(6)
                .align_y(Alignment::Center)
                .into()
        };
        let refresh_btn = button(refresh_label)
            .width(Length::Fill)
            .padding([6, 10])
            .on_press(Message::RefreshClicked);

        // Core Category Filters
        let (total_feeds, total_articles, unread_articles) = self.stats;

        let all_btn = self.filter_button(
            ActiveFilter::All,
            None,
            "All Stories",
            &total_articles.to_string(),
        );

        let unread_btn = self.filter_button(
            ActiveFilter::Unread,
            None,
            "Unread",
            &unread_articles.to_string(),
        );

        // From the archive, like the counts above (the story list only holds
        // the current view, and only its loaded part)
        let starred_btn = self.filter_button(
            ActiveFilter::Starred,
            Some(Icon::StarFilled),
            "Starred",
            &self.starred_total.to_string(),
        );

        let mut categories = column![all_btn, unread_btn, starred_btn].spacing(4);
        // Stories sorted out of their folders (see the trainer)
        if !self.tag_views.is_empty() {
            categories = categories.push(text("TAGS").size(11).style(dim_text));
            for tag in &self.tag_views {
                let badge = if tag.unread_count > 0 { tag.unread_count.to_string() } else { String::new() };
                let menu = self.tag_menu.filter(|m| m.tag_id == tag.id).map(|m| self.tag_menu_view(tag, m.confirm_delete));
                categories = categories.push(
                    context_menu(self.filter_button(ActiveFilter::Tag(tag.id), Some(Icon::Tag), &tag.name, &badge))
                        .menu(menu)
                        .on_dismiss(Message::CloseTagMenu)
                        .on_escape(Message::EscapePressed)
                        .on_right_press(Message::OpenTagMenu(tag.id)),
                );
            }
        }

        // Subscriptions & Folders Header
        let subscriptions_header = row![
            text("SUBSCRIPTIONS").size(11).style(dim_text),
            horizontal_space(),
            button(text("+ Feed").size(11))
                .padding([2, 6])
                .style(button::secondary)
                .on_press(Message::OpenAddFeed),
            button(text("+ Folder").size(11))
                .padding([2, 6])
                .style(button::secondary)
                .on_press(Message::ShowNewFolderInput),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        // New Folder Input Row (Immediately focused on creation!)
        let mut tree_items = column![].spacing(4);

        if self.show_new_folder_input {
            let new_folder_box = container(
                row![
                    text_input("Folder name...", &self.new_folder_input)
                        .id(text_input::Id::new(FOLDER_INPUT_ID))
                        .on_input(Message::NewFolderInputChanged)
                        .on_submit(Message::CreateFolderClicked)
                        .padding(5)
                        .size(12),
                    button(text("Create").size(11))
                        .padding([4, 8])
                        .style(button::primary)
                        .on_press(Message::CreateFolderClicked),
                    button(text("×").size(12))
                        .padding([4, 6])
                        .style(button::text)
                        .on_press(Message::CancelNewFolderInput),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding(4);

            tree_items = tree_items.push(new_folder_box);
        }


        let is_dragging = self.dragging_feed.is_some();
        let is_dragging_folder = self.dragging_folder.is_some();

        // 1. Folders List with nested feeds (Akregator style + Drag & Drop Target)
        for folder in &self.folders {
            let is_expanded = self.expanded_folders.contains(&folder.id);
            let is_folder_active = self.active_filter == ActiveFilter::Folder(folder.id);
            let is_drop_hovered = self.drag_hover_target == Some(DropTarget::Folder(Some(folder.id)));

            let chevron = if is_expanded { "▼" } else { "▶" };

            let unread_badge = if folder.unread_count > 0 {
                format!("{}", folder.unread_count)
            } else {
                String::new()
            };

            {
                // Folder header row. While dragging, the same row doubles as the drop
                // target and is only restyled, never resized, so nothing below it
                // shifts under the cursor.
                let toggle_btn = button(text(chevron).size(10))
                    .padding([2, 4])
                    .style(button::text)
                    .on_press(Message::ToggleFolderExpand(folder.id));

                let renaming_name = self
                    .renaming_folder
                    .as_ref()
                    .filter(|(id, _)| *id == folder.id)
                    .map(|(_, name)| name);

                let folder_btn: Element<'_, Message> = if let Some(name) = renaming_name {
                    // In-place rename: Enter saves, Esc cancels
                    on_escape(
                        text_input("Folder name", name)
                            .id(text_input::Id::new(RENAME_FOLDER_INPUT_ID))
                            .on_input(Message::RenameFolderInputChanged)
                            .on_submit(Message::SubmitRenameFolder)
                            .size(13)
                            .padding([3, 6])
                            .width(Length::Fill),
                        Message::CancelRenameFolder,
                    )
                    .into()
                } else {
                    button(
                    row![
                        row![
                            icon(
                                Icon::Folder,
                                13.0,
                                if is_folder_active { Tint::OnPrimary } else { Tint::Text },
                            ),
                            text(&folder.name).size(13),
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center)
                        .width(Length::Fill),
                        if !unread_badge.is_empty() {
                            text(unread_badge).size(11).style(text::primary)
                        } else {
                            text("")
                        },
                    ]
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([4, 6])
                .style(if is_folder_active {
                    button::primary
                } else {
                    button::text
                })
                .on_press(Message::SelectFilter(ActiveFilter::Folder(folder.id)))
                .into()
                };

                let is_this_folder_dragged = self.dragging_folder == Some(folder.id);
                // Drag grip, like the feeds have, for reordering folders
                let grip = mouse_area(
                    container(grip_icon(is_this_folder_dragged))
                        .padding([4, 6])
                        .style(if is_this_folder_dragged {
                            container::bordered_box
                        } else {
                            container::transparent
                        }),
                )
                .on_press(Message::DragFolderStarted(folder.id))
                .interaction(if is_this_folder_dragged {
                    mouse::Interaction::Grabbing
                } else {
                    mouse::Interaction::Grab
                });

                let folder_header_row = row![
                    Element::from(grip),
                    Element::from(toggle_btn),
                    folder_btn,
                ]
                .spacing(2)
                .align_y(Alignment::Center);

                let folder_header = container(folder_header_row)
                    .width(Length::Fill)
                    .style(drop_zone_style(is_dragging, is_drop_hovered));

                // Insertion line while another folder is dragged over this one,
                // as an overlay so it never shifts the rows
                let insert_line: Element<'_, Message> = match self.folder_insert_edge(folder.id) {
                    Some(edge) => container(
                        container(Space::new(Length::Fill, Length::Fixed(2.0))).style(|theme: &Theme| {
                            container::Style {
                                background: Some(theme.extended_palette().primary.strong.color.into()),
                                ..Default::default()
                            }
                        }),
                    )
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_y(match edge {
                        InsertEdge::Top => iced::alignment::Vertical::Top,
                        InsertEdge::Bottom => iced::alignment::Vertical::Bottom,
                    })
                    .into(),
                    None => Space::new(Length::Shrink, Length::Shrink).into(),
                };

                let mut folder_drop_area = mouse_area(stack![folder_header, insert_line].width(Length::Fill));
                if is_dragging || (is_dragging_folder && !is_this_folder_dragged) {
                    folder_drop_area = folder_drop_area
                        .on_enter(Message::DragOverTarget(DropTarget::Folder(Some(folder.id))))
                        .on_exit(Message::DragLeaveTarget(DropTarget::Folder(Some(folder.id))))
                        .on_release(Message::DropOnTarget(DropTarget::Folder(Some(folder.id))))
                        .interaction(mouse::Interaction::Grabbing);
                }

                let menu = self
                    .folder_menu
                    .filter(|m| m.folder_id == folder.id && !is_dragging && !is_dragging_folder)
                    .map(|m| self.folder_menu_view(folder, m.confirm_delete));

                let mut header_with_menu = context_menu(folder_drop_area)
                    .menu(menu)
                    .on_dismiss(Message::CloseFolderMenu)
                    .on_escape(Message::EscapePressed);
                if !is_dragging && !is_dragging_folder {
                    header_with_menu =
                        header_with_menu.on_right_press(Message::OpenFolderMenu(folder.id));
                }

                tree_items = tree_items.push(header_with_menu);
            }

            // Nested Feeds under this folder
            if is_expanded {
                let feeds_in_folder: Vec<&Feed> = self
                    .feeds
                    .iter()
                    .filter(|f| f.folder_id == Some(folder.id))
                    .collect();

                if feeds_in_folder.is_empty() {
                    tree_items = tree_items.push(
                        row![
                            Space::with_width(18),
                            text("(empty folder)").size(11).style(dim_text),
                        ]
                    );
                } else {
                    for feed in feeds_in_folder {
                        tree_items = tree_items.push(self.feed_row(feed, true));
                    }
                }
            }
        }

        // 2. Uncategorized Drop Target & Feeds (Drag feeds OUT of folders into here!)
        let uncategorized_feeds: Vec<&Feed> = self
            .feeds
            .iter()
            .filter(|f| f.folder_id.is_none())
            .collect();

        tree_items = tree_items.push(Space::with_height(8));

        {
            // Uncategorized header: same size whether or not a drag is in progress
            // (single line, no wrapping) so the feed rows below it don't move.
            let is_over_uncategorized =
                is_dragging && self.drag_hover_target == Some(DropTarget::Folder(None));

            let uncat_header = container(
                text(if is_dragging {
                    "UNCATEGORIZED · drop here to remove from folder"
                } else {
                    "UNCATEGORIZED"
                })
                .size(10)
                .wrapping(text::Wrapping::None)
                .style(if is_over_uncategorized { text::primary } else { dim_text }),
            )
            .padding([5, 6])
            .width(Length::Fill)
            .style(drop_zone_style(is_dragging, is_over_uncategorized));

            let mut uncat_drop_area = mouse_area(uncat_header);
            if is_dragging {
                uncat_drop_area = uncat_drop_area
                    .on_enter(Message::DragOverTarget(DropTarget::Folder(None)))
                    .on_exit(Message::DragLeaveTarget(DropTarget::Folder(None)))
                    .on_release(Message::DropOnTarget(DropTarget::Folder(None)))
                    .interaction(mouse::Interaction::Grabbing);
            }

            tree_items = tree_items.push(uncat_drop_area);
        }

        for feed in uncategorized_feeds {
            tree_items = tree_items.push(self.feed_row(feed, false));
        }

        // Reserve a gutter so the scrollbar sits beside rows instead of overlapping their right edge
        let tree_scroll = scrollable(tree_items).spacing(4).height(Length::Fill);

        // Bottom: archive totals
        let db_status = column![
            horizontal_rule(1),
            text(format!(
                "{} folders | {} feeds | {} stories",
                self.folders.len(), total_feeds, total_articles
            ))
            .size(11)
            .style(dim_text),
        ]
        .spacing(4);

        container(
            column![
                title_bar,
                horizontal_rule(1),
                refresh_btn,
                horizontal_rule(1),
                categories,
                horizontal_rule(1),
                subscriptions_header,
                tree_scroll,
                db_status,
            ]
            .spacing(10)
            .padding(10),
        )
        .width(Length::Fixed(290.0))
        .height(Length::Fill)
        .into()
    }

    fn filter_button(
        &self,
        target_filter: ActiveFilter,
        leading_icon: Option<Icon>,
        label: &str,
        badge: &str,
    ) -> Element<'_, Message> {
        let is_selected = self.active_filter == target_filter;
        let label_owned = label.to_string();
        let badge_owned = badge.to_string();

        let mut label_row = row![].spacing(6).align_y(Alignment::Center).width(Length::Fill);
        if let Some(leading_icon) = leading_icon {
            label_row = label_row.push(icon(
                leading_icon,
                13.0,
                if is_selected { Tint::OnPrimary } else { Tint::Text },
            ));
        }
        label_row = label_row.push(text(label_owned).size(13));

        button(
            row![
                label_row,
                if !badge.is_empty() {
                    text(badge_owned).size(12).style(dim_text)
                } else {
                    text("")
                },
            ]
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .padding([6, 10])
        .style(if is_selected {
            button::primary
        } else {
            button::text
        })
        .on_press(Message::SelectFilter(target_filter))
        .into()
    }

    fn view_article_list(&self) -> Element<'_, Message> {
        // Search & Filter Header
        let search_box = text_input("Search stories (FTS5 full text)...", &self.search_query)
            .on_input(Message::SearchChanged)
            .padding(6)
            .size(13);

        let list_header_label = match self.active_filter {
            ActiveFilter::All => format!("All Stories ({})", self.article_total),
            ActiveFilter::Unread => format!("Unread Stories ({})", self.article_total),
            ActiveFilter::Starred => format!("Starred Stories ({})", self.article_total),
            ActiveFilter::Folder(foid) => {
                let name = self
                    .folders
                    .iter()
                    .find(|f| f.id == foid)
                    .map(|f| f.name.as_str())
                    .unwrap_or("Folder");
                format!("{} ({})", name, self.article_total)
            }
            ActiveFilter::Feed(fid) => {
                let name = self
                    .feeds
                    .iter()
                    .find(|f| f.id == fid)
                    .map(|f| f.title.as_str())
                    .unwrap_or("Feed");
                format!("{} ({})", name, self.article_total)
            }
            ActiveFilter::Tag(tid) => {
                let name = self.tag_views.iter().find(|t| t.id == tid).map(|t| t.name.as_str()).unwrap_or("Tag");
                format!("{} ({})", name, self.article_total)
            }
        };

        let mut header_label = row![].spacing(6).align_y(Alignment::Center).width(Length::Fill);
        if matches!(self.active_filter, ActiveFilter::Folder(_)) {
            header_label = header_label.push(icon(Icon::Folder, 14.0, Tint::Text));
        }
        if matches!(self.active_filter, ActiveFilter::Tag(_)) {
            header_label = header_label.push(icon(Icon::Tag, 14.0, Tint::Text));
        }
        header_label = header_label.push(text(list_header_label).size(14));

        let mut header_row = row![header_label].spacing(6).align_y(Alignment::Center);
        // Pointless in the Unread view, where everything is unread
        if self.active_filter != ActiveFilter::Unread {
            header_row = header_row.push(
                button(text("Unread first").size(12))
                    .padding([4, 8])
                    // Highlighted while on
                    .style(if self.unread_first { button::primary } else { button::secondary })
                    .on_press(Message::ToggleUnreadFirst),
            );
            if self.unread_first {
                header_row = header_row.push(
                    button(text("Oldest unread").size(12))
                        .padding([4, 8])
                        .style(button::secondary)
                        .on_press(Message::JumpToOldestUnread),
                );
            }
        }

        // List of Articles
        let mut article_items = column![].spacing(6);

        if self.articles.is_empty() {
            let empty_msg = if !self.search_query.is_empty() {
                "No stories match your search query."
            } else if self.feeds.is_empty() {
                "No feeds added yet. Click + Feed on the left to start archiving!"
            } else {
                "No stories found in this view."
            };

            article_items = article_items.push(
                container(text(empty_msg).size(13).style(dim_text))
                    .padding(20)
                    .center_x(Length::Fill),
            );
        } else {
            for article in self.articles.iter().take(self.article_render_limit) {
                let is_selected = self.selected_article_id == Some(article.id);

                let feed_name = article.feed_title.as_deref().unwrap_or("RSS");
                let date_str = article
                    .shown_date()
                    .map(format_date)
                    .unwrap_or_else(|| "Unknown date".to_string());

                let star_btn = button(if article.is_starred {
                    icon(Icon::StarFilled, 14.0, Tint::Gold)
                } else {
                    icon(Icon::Star, 14.0, Tint::Secondary)
                })
                    .padding([2, 6])
                    .style(button::text)
                    .on_press(Message::ToggleStar(article.id));

                let card_title = text(&article.title)
                    .size(13)
                    .style(move |theme: &Theme| text::Style { color: Some(title_color(theme, article.is_read)) });

                let meta_row = row![
                    text(feed_name).size(11).style(dim_text),
                    text("•").size(11).style(dim_text),
                    text(date_str).size(11).style(dim_text),
                ]
                .spacing(4);

                let card_content = column![card_title, meta_row].spacing(3).width(Length::Fill);

                let item_btn = button(row![star_btn, card_content].spacing(6).align_y(Alignment::Center))
                    .width(Length::Fill)
                    .padding(8)
                    .style(move |theme, status| story_card(theme, status, is_selected))
                    .on_press(Message::SelectArticle(article.id));

                let menu = (self.article_menu == Some(article.id)).then(|| article_menu_view(article));
                let card = container(
                    context_menu(item_btn)
                        .menu(menu)
                        .on_right_press(Message::OpenArticleMenu(article.id))
                        .on_dismiss(Message::CloseArticleMenu),
                );
                // So the arrow keys can find the cards to scroll by
                let card = card.id(story_card_id(article.id));
                article_items = article_items.push(card);
            }

            let remaining = self.article_total.saturating_sub(self.articles.len());
            if remaining > 0 {
                article_items = article_items.push(
                    button(
                        text(format!(
                            "Show {} more ({} remaining)",
                            remaining.min(ARTICLE_PAGE_SIZE),
                            remaining
                        ))
                        .size(12)
                        .width(Length::Fill)
                        .align_x(iced::alignment::Horizontal::Center),
                    )
                    .width(Length::Fill)
                    .padding(8)
                    .style(button::text)
                    .on_press(Message::ShowMoreArticles),
                );
            }
        }

        // Room for the scrollbar, so it doesn't cover the cards' right outline
        let article_items = article_items.padding(iced::Padding { right: 12.0, ..iced::Padding::ZERO });
        let scroll_list = scrollable(article_items)
            .id(article_list_scroll_id())
            .width(Length::Fill)
            .height(Length::Fill);
        // Stories arriving or leaving don't move what's being read
        let scroll_list = keep_place(
            scroll_list,
            self.list_generation,
            self.selected_article_id.map(story_card_id),
        );

        container(
            column![search_box, header_row, horizontal_rule(1), scroll_list]
                .spacing(8)
                .padding(10),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn view_reader(&self) -> Element<'_, Message> {
        let selected_article = self.open_article.clone();

        match selected_article {
            None => container(
                column![
                    text("No Story Selected").size(18),
                    text("Select an article from the list to view its contents.")
                        .size(13)
                        .style(dim_text),
                ]
                .spacing(6)
                .align_x(Alignment::Center),
            )
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),

            Some(art) => {
                // Header details
                // Before fields are moved out of `art` below
                let body = match &self.reader_body {
                    Some((id, blocks)) if *id == art.id => self.story_body(blocks, true),
                    // Not prepared yet (bodies are loaded when a story is opened)
                    _ => Space::with_height(0).into(),
                };
                let date_str = art
                    .shown_date()
                    .map(format_date)
                    .unwrap_or_else(|| "Unknown date".to_string());
                let title = text(art.title).size(22);

                let feed = self.feeds.iter().find(|f| f.id == art.feed_id);
                let feed_title = art.feed_title.unwrap_or_else(|| "Feed".to_string());
                let folder_name = feed
                    .and_then(|f| f.folder_id)
                    .and_then(|foid| self.folders.iter().find(|fld| fld.id == foid))
                    .map(|fld| fld.name.clone());


                let mut meta_items = row![
                    text(format!("Feed: {}", feed_title)).size(12).style(dim_text),
                ]
                .spacing(6);

                if let Some(ref fld) = folder_name {
                    meta_items = meta_items.push(text("•").size(12).style(dim_text));
                    meta_items = meta_items.push(
                        row![
                            icon(Icon::Folder, 12.0, Tint::Secondary),
                            text(fld.clone()).size(12).style(dim_text),
                        ]
                        .spacing(4)
                        .align_y(Alignment::Center),
                    );
                }

                meta_items = meta_items.push(text("•").size(12).style(dim_text));
                meta_items = meta_items.push(text(format!("Date: {}", date_str)).size(12).style(dim_text));

                if let Some(author) = art.author {
                    meta_items = meta_items.push(text("•").size(12).style(dim_text));
                    meta_items = meta_items.push(text(format!("By: {}", author)).size(12).style(dim_text));
                }

                // Actions toolbar
                let mut action_row = row![
                    button(text(if art.is_read { "Mark Unread" } else { "Mark Read" }).size(12))
                        .padding([4, 10])
                        .style(button::secondary)
                        .on_press(Message::ToggleRead(art.id)),
                    button(
                        row![
                            if art.is_starred {
                                icon(Icon::StarFilled, 12.0, Tint::Gold)
                            } else {
                                icon(Icon::Star, 12.0, Tint::OnSecondary)
                            },
                            text(if art.is_starred { "Starred" } else { "Star" }).size(12),
                        ]
                        .spacing(5)
                        .align_y(Alignment::Center),
                    )
                        .padding([4, 10])
                        .style(button::secondary)
                        .on_press(Message::ToggleStar(art.id)),
                ]
                .spacing(8);

                // Correcting its tag: taking it out of the one it's in, or
                // moving it into one its folder uses
                let story_folder = feed.and_then(|f| f.folder_id);
                match art.tag_id.and_then(|t| self.tag_views.iter().find(|v| v.id == t)) {
                    Some(tag) => {
                        action_row = action_row.push(
                            button(
                                row![icon(Icon::Tag, 12.0, Tint::OnSecondary), text(format!("Not in {}", tag.name)).size(12)]
                                    .spacing(5)
                                    .align_y(Alignment::Center),
                            )
                            .padding([4, 10])
                            .style(button::secondary)
                            .on_press(Message::CorrectTag(art.id, tag.id, false)),
                        );
                    }
                    None => {
                        for tag in self.tag_views.iter().filter(|t| {
                            story_folder.is_some_and(|f| self.folder_tags.contains(&(f, t.id)))
                        }) {
                            action_row = action_row.push(
                                button(
                                    row![icon(Icon::Tag, 12.0, Tint::OnSecondary), text(format!("Move to {}", tag.name)).size(12)]
                                        .spacing(5)
                                        .align_y(Alignment::Center),
                                )
                                .padding([4, 10])
                                .style(button::secondary)
                                .on_press(Message::CorrectTag(art.id, tag.id, true)),
                            );
                        }
                    }
                }

                if let Some(url) = art.url {
                    let open_btn = button(
                        row![
                            icon(Icon::ExternalLink, 12.0, Tint::OnPrimary),
                            text("Open in Browser").size(12),
                        ]
                        .spacing(5)
                        .align_y(Alignment::Center),
                    )
                        .padding([4, 10])
                        .style(button::primary)
                        .on_press(Message::OpenUrl(url));
                    action_row = action_row.push(open_btn);
                }

                // Fill the reader's width: a shrink-sized scrollable is only as wide
                // as its text, which leaves the scrollbar mid-window for short stories
                // The scrollable spans the reader (scrollbar at the window edge); the
                // text inside it is a centered column
                let body_scroll = scrollable(reading_column(
                    column![body].spacing(10).padding([10, 0]),
                ))
                .id(reader_scroll_id())
                .width(Length::Fill)
                .height(Length::Fill)
                .direction(scrollable::Direction::Vertical(
                    scrollable::Scrollbar::new().width(10).scroller_width(10).spacing(4),
                ));

                // Footer with permanent archival info
                let footer = column![
                    horizontal_rule(1),
                    row![
                        text(format!("Permanently archived in SQLite (ID: #{})", art.id))
                            .size(11)
                            .style(dim_text),
                        horizontal_space(),
                        text(format!(
                            "Fetched: {}",
                            art.fetched_at.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M")
                        ))
                            .size(11)
                            .style(dim_text),
                    ],
                ]
                .spacing(4);

                // The find bar goes in the header, not before it: widgets keep
                // their state (the story's scroll position) by their place in
                // the layout, so the scrollable's place mustn't change
                let mut header = column![].spacing(12);
                if let Some(find) = &self.find {
                    header = header.push(self.find_bar(find));
                }
                // Wrap so a narrow reader moves items to a new line instead of squeezing them
                let header = header.push(
                    column![title, meta_items.wrap(), action_row.wrap(), horizontal_rule(1)].spacing(12),
                );
                let reader = container(
                    column![gutter(reading_column(header)), body_scroll, gutter(reading_column(footer))]
                        .spacing(12)
                        .padding(20),
                )
                .width(Length::Fill)
                .height(Length::Fill);
                // While the find bar is open: Esc closes it, and F3 / Shift+F3
                // or Shift+Enter go through matches, even while typing in it
                // (its text field would otherwise keep those keys). Always in
                // the layout, doing nothing while the bar is closed, so opening
                // and closing it doesn't move the story's scroll position.
                let find_open = self.find.is_some();
                on_key_press(reader, move |key, modifiers| {
                    use iced::keyboard::key::Named;
                    if !find_open {
                        return None;
                    }
                    match key.as_ref() {
                        iced::keyboard::Key::Named(Named::Escape) => Some(Message::CloseFind),
                        iced::keyboard::Key::Named(Named::F3) if modifiers.shift() => Some(Message::FindPrevious),
                        iced::keyboard::Key::Named(Named::F3) => Some(Message::FindNext),
                        iced::keyboard::Key::Named(Named::Enter) if modifiers.shift() => Some(Message::FindPrevious),
                        _ => None,
                    }
                })
                .first()
                .into()
            }
        }
    }

    pub fn theme(&self, _window: iced::window::Id) -> Theme {
        if self.light_mode {
            Theme::Light
        } else {
            Theme::Dark
        }
    }
}

/// Embeds the stories in folders with tags that need it, then sorts stories
/// into tags (see `shreader_tags::store`). Embedding needs the language
/// model, which the trainer downloads; without it, stories are sorted by
/// your answers and the embeddings there are. The model is unloaded after
/// (about 90 MB, only needed for a moment after each refresh).
fn sort_stories(db: &Database) -> anyhow::Result<usize> {
    use shreader_tags::{embedder, store};
    let has_tags = !db.with_conn(|c| store::folder_tags(c))?.is_empty();
    let dir = embedder::model_dir(db.path());
    if has_tags && embedder::model_present(&dir) {
        let embedded = store::embed_new_stories(|f| db.with_conn(|c| f(c)), &dir);
        embedder::release();
        embedded?;
    }
    db.with_conn(|c| store::sort_into_tags(c))
}

/// When a story was published, for the list: how long ago, or after a week
/// the date, in the computer's time zone.
fn format_date(dt: DateTime<Utc>) -> String {
    format_date_in(dt, Utc::now(), &chrono::Local)
}

/// `format_date` as of `now`, with dates in time zone `zone`.
fn format_date_in<Z: chrono::TimeZone>(dt: DateTime<Utc>, now: DateTime<Utc>, zone: &Z) -> String
where
    Z::Offset: std::fmt::Display,
{
    let diff = now.signed_duration_since(dt);

    if diff.num_minutes() < 60 {
        format!("{}m ago", diff.num_minutes().max(1))
    } else if diff.num_hours() < 24 {
        format!("{}h ago", diff.num_hours())
    } else if diff.num_days() < 7 {
        format!("{}d ago", diff.num_days())
    } else {
        dt.with_timezone(zone).format("%b %d, %Y").to_string()
    }
}

/// Drag handle drawn as a 2x3 grid of dots. Built from widgets rather than a
/// glyph like "⠿", which the default font doesn't contain (renders as tofu).
fn grip_icon<'a>(active: bool) -> Element<'a, Message> {
    let dot = move || {
        container(Space::new(Length::Fixed(3.0), Length::Fixed(3.0))).style(move |theme: &Theme| {
            let palette = theme.extended_palette();
            let color = if active {
                palette.primary.base.color
            } else {
                dim_color(theme)
            };
            container::Style {
                background: Some(color.into()),
                border: iced::border::rounded(1.5),
                ..Default::default()
            }
        })
    };
    let dot_row = move || row![dot(), dot()].spacing(2);
    column![dot_row(), dot_row(), dot_row()].spacing(2).into()
}

/// Style for folder / Uncategorized headers. It only changes colors (borders
/// don't affect layout), so starting or ending a drag never resizes anything.
fn drop_zone_style(
    is_dragging: bool,
    is_hovered: bool,
) -> impl Fn(&Theme) -> container::Style {
    move |theme: &Theme| {
        if !is_dragging {
            return container::Style::default();
        }
        let palette = theme.extended_palette();
        let (background, border_color) = if is_hovered {
            (palette.primary.weak.color, palette.primary.strong.color)
        } else {
            (palette.background.weak.color, palette.background.strong.color)
        };
        container::Style {
            background: Some(background.into()),
            border: iced::Border {
                color: border_color,
                width: 1.0,
                radius: 4.0.into(),
            },
            ..Default::default()
        }
    }
}

/// The floating card that holds a right-click menu.
fn menu_card<'a>(body: impl Into<Element<'a, Message>>, width: f32) -> Element<'a, Message> {
    container(body)
        .width(Length::Fixed(width))
        .padding(4)
        .style(|theme: &Theme| {
            let palette = theme.extended_palette();
            container::Style {
                background: Some(palette.background.base.color.into()),
                border: iced::Border {
                    color: palette.background.strong.color,
                    width: 1.0,
                    radius: 6.0.into(),
                },
                shadow: iced::Shadow {
                    color: iced::Color::from_rgba(0.0, 0.0, 0.0, 0.4),
                    offset: Vector::new(0.0, 3.0),
                    blur_radius: 10.0,
                },
                ..Default::default()
            }
        })
        .into()
}

/// A dialog card over a dimmed backdrop that blocks the app behind it.
/// Esc publishes `on_cancel`.
fn modal<'a>(form: impl Into<Element<'a, Message>>, on_cancel: Message) -> Element<'a, Message> {
    let card = container(form)
        .width(Length::Fixed(440.0))
        .padding(18)
        .style(|theme: &Theme| {
            let palette = theme.extended_palette();
            container::Style {
                background: Some(palette.background.base.color.into()),
                border: iced::Border {
                    color: palette.background.strong.color,
                    width: 1.0,
                    radius: 8.0.into(),
                },
                shadow: iced::Shadow {
                    color: iced::Color::from_rgba(0.0, 0.0, 0.0, 0.5),
                    offset: Vector::new(0.0, 6.0),
                    blur_radius: 24.0,
                },
                ..Default::default()
            }
        });

    // The backdrop swallows clicks so nothing underneath reacts while the dialog
    // is open. It deliberately doesn't cancel: `stack` passes clicks on blank
    // parts of the card down to this layer, and a stray click shouldn't throw
    // away edits. Cancel / Esc close the dialog.
    let backdrop = mouse_area(
        container(Space::new(Length::Fill, Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_theme: &Theme| container::Style {
                background: Some(iced::Color::from_rgba(0.0, 0.0, 0.0, 0.45).into()),
                ..Default::default()
            }),
    )
    .on_press(Message::Noop)
    .on_right_press(Message::Noop)
    .on_middle_press(Message::Noop)
    .interaction(mouse::Interaction::Idle);

    // on_escape: a focused text field would otherwise swallow Esc
    on_escape(stack![
        backdrop,
        // Anchored near the top rather than vertically centered, so when an
        // error line appears the card grows downward and the fields and
        // buttons stay where they are.
        container(card)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Center)
            .padding(iced::Padding::ZERO.top(140)),
    ], on_cancel)
    .into()
}

fn uncategorized_choice() -> FolderChoice {
    FolderChoice { id: None, name: "Uncategorized".to_string() }
}

/// Turns typed input into a feed URL: adds https:// when no scheme was typed,
/// and accepts only http(s) URLs with a host.
fn normalize_feed_url(input: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() || input.contains(char::is_whitespace) {
        return None;
    }
    let candidate = if input.contains("://") {
        input.to_string()
    } else {
        format!("https://{}", input)
    };
    let parsed = url::Url::parse(&candidate).ok()?;
    let host = parsed.host_str()?;
    // "https://foo" alone is almost certainly still being typed
    if !matches!(parsed.scheme(), "http" | "https") || !(host.contains('.') || host == "localhost") {
        return None;
    }
    Some(candidate)
}

/// Centers `content` in a column at most `READER_TEXT_MAX_WIDTH` wide, so the
/// story doesn't hug the left edge of a wide reader pane.
fn reading_column<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(container(content).width(Length::Fill).max_width(READER_TEXT_MAX_WIDTH))
        .center_x(Length::Fill)
        .into()
}


/// The story as text and image blocks for the reader.
///
/// Built from the HTML rather than the stored `content_text`: that one is
/// hard-wrapped at 80 columns (it's made for search) and has no images.
fn reader_blocks(article: &Article) -> Vec<Block> {
    // Runs on the UI thread: a panic in the HTML conversion (a library bug
    // hit by odd story content) would close the app. Fall back to the plain
    // text stored for the story instead.
    let blocks = std::panic::catch_unwind(|| {
        article
            .content_html
            .as_deref()
            .or(article.summary.as_deref())
            .map(|html| story_content::blocks(html, article.url.as_deref()))
            .unwrap_or_default()
    })
    .unwrap_or_default();
    if !blocks.is_empty() {
        return blocks;
    }
    vec![Block::Text {
        text: article
            .content_text
            .clone()
            .unwrap_or_else(|| "No content available for this story.".to_string()),
        links: Vec::new(),
    }]
}

/// Leaves room on the right matching the story's scrollbar (see `READER_SCROLLBAR_GUTTER`).
fn gutter<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content)
        .padding(iced::Padding::ZERO.right(READER_SCROLLBAR_GUTTER))
        .into()
}

/// Contents of a story's right-click menu. Items that wouldn't change anything
/// (or have nothing to open) are shown disabled.
fn article_menu_view(article: &Article) -> Element<'_, Message> {
    let menu_item = |label: &'static str, message: Option<Message>| {
        button(text(label).size(13))
            .width(Length::Fill)
            .padding([5, 10])
            .style(button::text)
            .on_press_maybe(message)
    };
    let body = column![
        menu_item(
            "Mark read",
            (!article.is_read).then_some(Message::SetArticleRead(article.id, true)),
        ),
        menu_item(
            "Mark unread",
            article.is_read.then_some(Message::SetArticleRead(article.id, false)),
        ),
        horizontal_rule(1),
        menu_item(
            "Open in browser",
            article.url.clone().map(Message::OpenArticleInBrowser),
        ),
    ]
    .spacing(2);
    menu_card(body, 170.0)
}

/// " Held back some new stories from …" for feeds that sent more than they
/// may add at once (empty if none did).
fn held_back_note(summaries: &[crate::models::FeedSyncSummary]) -> String {
    let mut limited: Vec<&str> = summaries.iter().filter(|s| s.limited).map(|s| s.feed_title.as_str()).collect();
    if limited.is_empty() {
        return String::new();
    }
    limited.sort_unstable_by_key(|t| t.to_lowercase());
    const NAMED: usize = 5;
    let mut names = limited.iter().take(NAMED).copied().collect::<Vec<_>>().join(", ");
    if limited.len() > NAMED {
        names += &format!(" and {} more", limited.len() - NAMED);
    }
    format!(
        " Held back some new stories from {} (more than a feed may add at once); later refreshes pick them up if the feed still lists them.",
        names
    )
}

/// A link from a story, checked before it's opened: only http(s) is passed
/// on, since the desktop would also open local files, launchers and other
/// apps' URL schemes.
fn web_link(url: &str) -> Result<url::Url, String> {
    let parsed = url::Url::parse(url.trim()).map_err(|_| format!("Not a valid link: {}", url))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("Only web links are opened, not '{}:' links", parsed.scheme()));
    }
    Ok(parsed)
}

/// Opens a story's link in the background: in the Firefox profile in
/// `firefox_profile` if one is chosen (see `browser`), otherwise in the
/// default browser, which is also the fallback. A problem shows in the
/// status bar.
fn open_link(url: &str, firefox_profile: Option<PathBuf>) -> Task<Message> {
    let link = match web_link(url) {
        Ok(link) => link,
        Err(e) => return Task::done(Message::LinkNotOpened(e)),
    };
    Task::future(async move {
        let mut fallback_reason = None;
        if let Some(dir) = firefox_profile {
            match browser::open_in_firefox(&dir, &link).await {
                Ok(()) => return Message::Noop,
                Err(e) => fallback_reason = Some(e),
            }
        }
        match (open_in_browser(link).await, fallback_reason) {
            (Ok(()), None) => Message::Noop,
            (Ok(()), Some(reason)) => Message::LinkNotOpened(format!("{}. Opened in the default browser instead.", reason)),
            (Err(e), _) => Message::LinkNotOpened(e),
        }
    })
}

/// Opens a web link in the default browser, through the desktop portal
/// (org.freedesktop.portal.OpenURI): the standard way, which also works
/// from a Flatpak sandbox. Without a portal service, `xdg-open` is used.
async fn open_in_browser(link: url::Url) -> Result<(), String> {
    use ashpd::desktop::ResponseError;
    use ashpd::desktop::open_uri::OpenFileRequest;

    match OpenFileRequest::default().send_uri(&link).await {
        Ok(request) => match request.response() {
            // Cancelled: the user closed the portal's app chooser
            Ok(()) | Err(ashpd::Error::Response(ResponseError::Cancelled)) => Ok(()),
            Err(e) => Err(format!("Couldn't open the link: {}", e)),
        },
        Err(e) => {
            tracing::debug!("No desktop portal to open links ({}); using xdg-open", e);
            let status = tokio::process::Command::new("xdg-open")
                .arg(link.as_str())
                .status()
                .await
                .map_err(|e| format!("Couldn't start the browser: {}", e))?;
            if status.success() {
                Ok(())
            } else {
                Err("Couldn't open the link: no browser responded".to_string())
            }
        }
    }
}

/// Runs a scroll task, then has the window redrawn.
///
/// iced applies scrolling (a widget operation) without asking for a redraw,
/// so on Wayland, where windows only redraw when asked, the new position
/// only appeared with the next event, such as moving the mouse. Any message
/// makes iced redraw.
fn then_redraw(scroll: Task<Message>) -> Task<Message> {
    scroll.chain(Task::done(Message::Noop))
}

/// Schedules `release_memory` shortly after a story with images is closed:
/// iced's renderer drops the images when it next draws without them, so
/// trimming right away would find nothing to give back.
fn release_memory_soon() -> Task<Message> {
    Task::perform(tokio::time::sleep(std::time::Duration::from_secs(2)), |_| {
        Message::ReleaseMemory
    })
}

/// Hands memory the allocator is holding on to back to the OS.
///
/// glibc keeps freed memory for reuse, so after viewing an image-heavy story
/// the process stayed hundreds of MB larger even though the images were gone.
fn release_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim only releases free heap pages; no pointers are affected
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Story text size, and how it wraps (shared with `link_hover`, whose
/// layout has to match the text editor's exactly)
const READER_TEXT_SIZE: f32 = 14.0;
const READER_TEXT_WRAPPING: iced::widget::text::Wrapping = iced::widget::text::Wrapping::WordOrGlyph;

/// Color of links in story text: a light blue on the dark theme, a deeper
/// one on the light theme so it stays readable on white
fn link_color(theme: &Theme) -> Color {
    if theme.extended_palette().is_dark {
        Color::from_rgb(0.45, 0.70, 1.0)
    } else {
        Color::from_rgb(0.08, 0.38, 0.78)
    }
}

/// Colors the links in a story text block (the text editor's highlighter
/// hook): given each block's links, it marks their ranges line by line.
struct LinkHighlighter {
    links: std::sync::Arc<Vec<LinkSpan>>,
    line: usize,
}

impl iced::advanced::text::Highlighter for LinkHighlighter {
    type Settings = std::sync::Arc<Vec<LinkSpan>>;
    type Highlight = ();
    type Iterator<'a> = std::vec::IntoIter<(std::ops::Range<usize>, ())>;

    fn new(links: &Self::Settings) -> Self {
        Self { links: links.clone(), line: 0 }
    }

    fn update(&mut self, links: &Self::Settings) {
        self.links = links.clone();
        self.line = 0;
    }

    fn change_line(&mut self, line: usize) {
        self.line = line;
    }

    fn highlight_line(&mut self, _text: &str) -> Self::Iterator<'_> {
        let line = self.line;
        self.line += 1;
        self.links
            .iter()
            .filter(|link| link.line == line)
            .map(|link| (link.start..link.end, ()))
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn current_line(&self) -> usize {
        self.line
    }
}

/// Title color of a story in the list: green until it's read, then the
/// theme's text color. The green is darker on the light theme, so it
/// reads on white.
fn title_color(theme: &Theme, is_read: bool) -> Color {
    let palette = theme.extended_palette();
    match (is_read, palette.is_dark) {
        (true, _) => palette.background.base.text,
        (false, true) => Color::from_rgb(0.36, 0.84, 0.49),
        (false, false) => Color::from_rgb(0.05, 0.50, 0.22),
    }
}

/// A story in the list: the page background with a grey outline, so the
/// colored titles stay readable. Hovering brightens the outline; the open
/// story gets a thicker accent outline instead of a filled background.
fn story_card(theme: &Theme, status: button::Status, selected: bool) -> button::Style {
    let palette = theme.extended_palette();
    let (color, width) = if selected {
        (palette.primary.base.color, 2.0)
    } else {
        match status {
            button::Status::Hovered | button::Status::Pressed => (palette.background.strong.text.scale_alpha(0.6), 1.0),
            _ => (palette.background.strong.color, 1.0),
        }
    };
    button::Style {
        background: Some(palette.background.base.color.into()),
        text_color: palette.background.base.text,
        border: iced::Border {
            color,
            width,
            radius: 4.0.into(),
        },
        ..button::Style::default()
    }
}

/// The story list's scrollable.
fn article_list_scroll_id() -> scrollable::Id {
    scrollable::Id::new("article-list")
}

/// The open story's reader.
fn reader_scroll_id() -> scrollable::Id {
    scrollable::Id::new("reader")
}

/// How far one Up/Down arrow press scrolls the open story, in pixels
/// (about three lines; holding the key repeats it).
const READER_ARROW_STEP: f32 = 60.0;

/// A story's card in the list.
fn story_card_id(article_id: i64) -> container::Id {
    container::Id::new(format!("story-{}", article_id))
}

/// Where links open: an entry in Settings' "Open links in" picker
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkOpener {
    DefaultBrowser,
    Firefox(FirefoxProfile),
}

impl std::fmt::Display for LinkOpener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinkOpener::DefaultBrowser => f.write_str("Default browser"),
            LinkOpener::Firefox(profile) => write!(f, "Firefox: {}", profile.name),
        }
    }
}

/// What the story list is showing (see `RssApp::load_list_page`)
#[derive(Debug, Clone, PartialEq, Eq)]
struct ListView {
    filter: ActiveFilter,
    search: String,
    unread_first: bool,
}

/// The reloaded story list, in the order it was shown: `shown`'s stories
/// that are still in the view (in `fresh`, the database's new page, or in
/// `still_in`), each followed by the stories new to the list that the
/// database put after it. New stories it put before them all come first.
fn keep_order(shown: &[Article], fresh: Vec<Article>, still_in: Vec<Article>) -> Vec<Article> {
    let shown_ids: HashSet<i64> = shown.iter().map(|a| a.id).collect();
    let mut current: HashMap<i64, Article> = still_in.into_iter().map(|a| (a.id, a)).collect();
    let mut first = Vec::new();
    let mut after: HashMap<i64, Vec<Article>> = HashMap::new();
    let mut previous = None;
    for article in fresh {
        if shown_ids.contains(&article.id) {
            previous = Some(article.id);
            current.insert(article.id, article);
        } else if let Some(id) = previous {
            after.entry(id).or_default().push(article);
        } else {
            first.push(article);
        }
    }

    let mut list = first;
    for article in shown {
        // Up to date (read, starred, title) from the database
        if let Some(article) = current.remove(&article.id) {
            list.push(article);
        }
        list.extend(after.remove(&article.id).unwrap_or_default());
    }
    list
}

/// The current find match (reported by `story_text`, to scroll to it)
fn find_match_id() -> container::Id {
    container::Id::new("find-match")
}

#[cfg(test)]
mod tests {
    use super::{format_size, web_link, ImageState, RefreshInterval, RssApp};

    /// The sidebar's Starred count covers the whole archive, whichever view
    /// is open.
    #[test]
    fn starred_count_is_for_the_whole_archive() {
        let db = crate::db::Database::open_in_memory().unwrap();
        let folder_a = db.create_folder("A").unwrap();
        let folder_b = db.create_folder("B").unwrap();
        for (url, folder) in [("https://a.example/rss", folder_a), ("https://b.example/rss", folder_b)] {
            let feed = db.add_or_update_feed(url, url, None, None, Some(folder)).unwrap();
            for n in 0..3 {
                let hash = format!("{}-{}", url, n);
                db.upsert_article(feed, None, &hash, &hash, None, None, None, None, None, None, None).unwrap();
            }
        }
        let (mut app, _) = RssApp::new(db.clone(), false);
        // Star one story in each folder, from folder A's view
        let in_a = app.articles[0].id;
        let _ = app.update(super::Message::ToggleStar(in_a));
        let in_b = db
            .get_articles(&crate::models::ArticleFilter { folder_id: Some(folder_b), ..Default::default() })
            .unwrap()[0]
            .id;
        let _ = app.update(super::Message::ToggleStar(in_b));
        for filter in [
            super::ActiveFilter::Folder(folder_a),
            super::ActiveFilter::Folder(folder_b),
            super::ActiveFilter::Starred,
            super::ActiveFilter::Unread,
        ] {
            let _ = app.update(super::Message::SelectFilter(filter.clone()));
            assert_eq!(app.starred_total, 2, "in {:?}", filter);
        }
    }

    /// Opening a different story closes the find bar; reopening the same
    /// one keeps it.
    #[test]
    fn find_bar_closes_on_another_story() {
        let db = crate::db::Database::open_in_memory().unwrap();
        let feed = db.add_or_update_feed("https://f.example/rss", "F", None, None, None).unwrap();
        for n in 0..2 {
            let hash = format!("story-{}", n);
            db.upsert_article(feed, None, &hash, &hash, None, None, Some("<p>the cat sat</p>"), None, None, None, None)
                .unwrap();
        }
        let (mut app, _) = RssApp::new(db, false);
        let _ = app.update(super::Message::SelectFilter(super::ActiveFilter::All));
        let (first, second) = (app.articles[0].id, app.articles[1].id);
        let _ = app.update(super::Message::SelectArticle(first));
        let _ = app.update(super::Message::OpenFind);
        let _ = app.update(super::Message::FindQueryChanged("cat".into()));
        assert_eq!(app.find.as_ref().map(|f| f.total()), Some(1));
        let _ = app.update(super::Message::SelectArticle(first));
        assert_eq!(app.find.as_ref().map(|f| f.total()), Some(1), "same story: kept");
        let _ = app.update(super::Message::SelectArticle(second));
        assert!(app.find.is_none(), "another story: closed");
    }

    /// With notifications off, no message pops up; turning them back on
    /// shows the next one.
    #[tokio::test]
    async fn notifications_can_be_silenced() {
        let db = crate::db::Database::open_in_memory().unwrap();
        let (mut app, _) = RssApp::new(db, false);
        let _ = app.update(super::Message::SetNotifications(false));
        let refused = || super::Message::LinkNotOpened("Only web links are opened".into());
        let _ = app.update(refused());
        assert_eq!(app.status_message, None);
        let _ = app.update(super::Message::SetNotifications(true));
        let _ = app.update(refused());
        assert!(app.status_message.is_some());
    }

    /// Story images download a few at a time, in order; switching stories
    /// cancels downloads and queued images the new story doesn't show.
    #[test]
    fn story_images_download_a_few_at_a_time() {
        let db = crate::db::Database::open_in_memory().unwrap();
        let (mut app, _) = RssApp::new(db, false);
        for n in 0..10 {
            let _ = app.update(super::Message::LoadStoryImage(format!("https://example.com/{}.png", n)));
        }
        assert_eq!(app.image_downloads.len(), super::MAX_IMAGE_DOWNLOADS);
        assert_eq!(app.image_queue.front().map(String::as_str), Some("https://example.com/4.png"));
        assert_eq!(app.image_queue.len(), 10 - super::MAX_IMAGE_DOWNLOADS);

        // A story showing images 1 and 7 only
        let keep = ["https://example.com/1.png", "https://example.com/7.png"];
        let blocks: Vec<_> = keep.iter().map(|src| crate::story_content::Block::Image { src: src.to_string() }).collect();
        app.prune_story_images(&blocks);
        assert_eq!(app.image_downloads.keys().map(String::as_str).collect::<Vec<_>>(), [keep[0]]);
        assert_eq!(app.image_queue, [keep[1]]);
    }

    /// Past the memory budget, the images loaded longest ago are released
    /// (keeping their size for the layout); the newest is never released.
    #[test]
    fn story_images_stay_within_memory_budget() {
        let db = crate::db::Database::open_in_memory().unwrap();
        let (mut app, _) = RssApp::new(db, false);
        // 20 images of 1600x4800 (~30 MB each, ~614 MB in all). The handles
        // are 1x1: the budget goes by the recorded size.
        for n in 1..=20u64 {
            app.story_images.insert(
                format!("img{}", n),
                ImageState::Raster {
                    handle: iced::widget::image::Handle::from_rgba(1, 1, vec![0; 4]),
                    width: 1600,
                    height: 4800,
                    order: n,
                },
            );
        }
        assert!(app.release_story_images_over_budget("img20"));
        let released: Vec<u64> = (1..=20)
            .filter(|n| matches!(app.story_images[&format!("img{}", n)], ImageState::Released { width: 1600, height: 4800 }))
            .collect();
        assert_eq!(released, (1..=7).collect::<Vec<_>>());
        // Within budget now: nothing more to release
        assert!(!app.release_story_images_over_budget("img20"));
    }

    #[test]
    fn only_web_links_are_opened() {
        // Refused before anything is launched
        for url in ["file:///etc/passwd", "javascript:alert(1)", "-x", "/home/user/run.desktop", "steam://run/1"] {
            assert!(web_link(url).is_err(), "{}", url);
        }
        assert!(web_link(" https://example.com/story ").is_ok());
    }

    #[test]
    fn size_labels() {
        assert_eq!(format_size(0), "1 KiB");
        assert_eq!(format_size(86 * 1024), "86 KiB");
        assert_eq!(format_size(4_404_019), "4.2 MiB");
        assert_eq!(format_size(60_659_000), "58 MiB");
        assert_eq!(format_size(1_395_864_371), "1.3 GiB");
    }

    #[test]
    fn refresh_interval_labels() {
        let label = |m| RefreshInterval(m).to_string();
        assert_eq!(label(1), "1 minute");
        assert_eq!(label(30), "30 minutes");
        assert_eq!(label(60), "1 hour");
        assert_eq!(label(90), "90 minutes");
        assert_eq!(label(720), "12 hours");
        assert_eq!(label(1440), "1 day");
        assert_eq!(label(2880), "2 days");
    }

    /// Dates in the list are in the computer's time zone: 03:00 UTC on
    /// Nov 2 is still Nov 1 in New York.
    #[test]
    fn dates_are_shown_in_the_local_time_zone() {
        use chrono::{TimeZone, Utc};
        let story = Utc.with_ymd_and_hms(2026, 11, 2, 3, 0, 0).unwrap();
        let now = story + chrono::Duration::days(30);
        let new_york = chrono::FixedOffset::west_opt(5 * 3600).unwrap();
        assert_eq!(super::format_date_in(story, now, &new_york), "Nov 01, 2026");
        assert_eq!(super::format_date_in(story, now, &Utc), "Nov 02, 2026");
        assert_eq!(super::format_date_in(story, story + chrono::Duration::hours(3), &new_york), "3h ago");
    }

    /// Sorting into tags finished
    fn sorted(app: &mut super::RssApp, result: Result<usize, String>) {
        let _ = app.update(super::Message::TagsSorted(result));
    }

    /// A feed already subscribed can be added again in another folder, but
    /// not twice in one, by adding or by moving it
    #[tokio::test]
    async fn a_feed_can_be_copied_to_another_folder_only() {
        let db = crate::db::Database::open_in_memory().unwrap();
        let tech = db.create_folder("Tech").unwrap();
        let news = db.create_folder("News").unwrap();
        let url = "https://f.example/rss";
        let original = db.add_feed(url, "F", Some(tech)).unwrap();
        let (mut app, _) = RssApp::new(db.clone(), false);

        let open_dialog = |app: &mut RssApp, folder: i64| {
            let _ = app.update(super::Message::OpenAddFeed);
            let _ = app.update(super::Message::AddFeedUrlChanged(url.to_string()));
            let choice = app.folder_choices().into_iter().find(|c| c.id == Some(folder)).unwrap();
            let _ = app.update(super::Message::AddFeedFolderSelected(choice));
            let _ = app.update(super::Message::SubmitAddFeed);
        };
        // Into the folder it's in: refused, the dialog stays open
        open_dialog(&mut app, tech);
        assert!(app.add_feed.as_ref().and_then(|d| d.error.as_ref()).is_some());
        assert_eq!(db.get_feeds().unwrap().len(), 1);
        let _ = app.update(super::Message::CancelAddFeed);

        // Into another folder: a second copy
        open_dialog(&mut app, news);
        assert!(app.add_feed.is_none());
        // The copy is added in the background, which tests don't run: here
        // it's added directly
        let copy = db.add_feed(url, "F", Some(news)).unwrap();
        app.reload_data();
        assert_eq!(app.feeds.iter().filter(|f| f.url == url).count(), 2);

        // Moving the copy in with the original: refused
        let _ = app.update(super::Message::MoveFeedTo(copy, Some(tech)));
        assert_eq!(db.get_feed(copy).unwrap().unwrap().folder_id, Some(news));
        assert!(app.status_message.as_ref().is_some_and(|(_, error)| *error));
        assert_eq!(db.get_feed(original).unwrap().unwrap().folder_id, Some(tech));
    }

    /// A web page typed into Add feed is swapped for the feed found on it;
    /// with several, choosing another swaps again without a new lookup
    #[tokio::test]
    async fn add_feed_uses_the_feed_found_on_a_web_page() {
        use crate::feed::{Discovery, FeedPreview, FoundFeed};
        let db = crate::db::Database::open_in_memory().unwrap();
        let (mut app, _) = RssApp::new(db, false);
        let _ = app.update(super::Message::OpenAddFeed);
        let _ = app.update(super::Message::AddFeedUrlChanged("https://blog.example".to_string()));
        let generation = app.add_feed.as_ref().unwrap().lookup_generation;
        let found = |url: &str, title: &str, story_count| FoundFeed {
            url: url.to_string(),
            preview: FeedPreview { title: Some(title.to_string()), story_count },
        };
        let posts = found("https://blog.example/feed.xml", "Posts", 10);
        let comments = found("https://blog.example/comments.xml", "Comments", 3);
        let page = Discovery::Page(vec![posts.clone(), comments.clone()]);
        let _ = app.update(super::Message::AddFeedLookupDone(generation, Ok(page)));

        let dialog = app.add_feed.as_ref().unwrap();
        assert_eq!((dialog.url.as_str(), dialog.name.as_str()), ("https://blog.example/feed.xml", "Posts"));
        assert_eq!(dialog.found.len(), 2);
        assert_eq!(dialog.lookup, super::FeedLookup::Found { story_count: 10, from_page: true });

        let _ = app.update(super::Message::AddFeedChooseFound(comments));
        let dialog = app.add_feed.as_ref().unwrap();
        assert_eq!((dialog.url.as_str(), dialog.name.as_str()), ("https://blog.example/comments.xml", "Comments"));
        assert_eq!(dialog.lookup_generation, generation, "no new lookup");

        // Typing a new address forgets the page's feeds
        let _ = app.update(super::Message::AddFeedUrlChanged("https://other.example".to_string()));
        assert!(app.add_feed.as_ref().unwrap().found.is_empty());
    }

    /// Reloading the view that's showing keeps the stories in the order
    /// they're shown: with Unread first, a story just read stays where it
    /// is and new stories go on top. Changing the view sorts afresh.
    #[tokio::test]
    async fn reloads_keep_the_list_in_its_order() {
        let db = crate::db::Database::open_in_memory().unwrap();
        let feed = db.add_or_update_feed("https://t.example/rss", "T", None, None, None).unwrap();
        let add = |n: usize| {
            let hash = format!("story-{}", n);
            db.upsert_article(feed, None, &hash, &hash, None, None, None, None, None, None, None).unwrap();
        };
        (0..4).for_each(add);

        let (mut app, _) = RssApp::new(db.clone(), false);
        let _ = app.update(super::Message::SelectFilter(super::ActiveFilter::All));
        if !app.unread_first {
            let _ = app.update(super::Message::ToggleUnreadFirst);
        }
        let ids = |app: &RssApp| app.articles.iter().map(|a| a.id).collect::<Vec<_>>();
        let start = ids(&app);
        assert_eq!(start.len(), 4);

        // Read the second story: still second after a reload
        let _ = app.update(super::Message::SelectArticle(start[1]));
        let generation = app.list_generation;
        app.reload_data();
        assert_eq!(ids(&app), start);
        assert!(app.articles[1].is_read);
        assert_eq!(app.list_generation, generation, "the same view, so the list keeps its place");

        // A new story arrives on top
        add(4);
        app.reload_data();
        let with_new = ids(&app);
        assert_eq!(with_new.len(), 5);
        assert!(!start.contains(&with_new[0]));
        assert_eq!(with_new[1..], start[..]);

        // Switching Unread first off and on sorts the read story last
        let _ = app.update(super::Message::ToggleUnreadFirst);
        let _ = app.update(super::Message::ToggleUnreadFirst);
        assert_eq!(ids(&app).last(), Some(&start[1]));
        assert!(app.list_generation > generation);
    }

    /// "Oldest unread" opens the last unread story, loading the list down
    /// to it when it's past the loaded part
    #[tokio::test]
    async fn jumps_to_the_oldest_unread_story() {
        let db = crate::db::Database::open_in_memory().unwrap();
        let feed = db.add_or_update_feed("https://t.example/rss", "T", None, None, None).unwrap();
        let count = super::ARTICLE_PAGE_SIZE + 5;
        for n in 0..count {
            let hash = format!("story-{}", n);
            // Oldest first: story-0 is the oldest
            let published = chrono::Utc::now() - chrono::Duration::hours((count - n) as i64);
            db.upsert_article(feed, None, &hash, &hash, None, None, None, None, None, Some(published), None).unwrap();
        }
        let all = db.get_articles(&Default::default()).unwrap();
        let oldest = all.last().unwrap().id;
        let second_oldest = all[all.len() - 2].id;
        // The oldest is read: the oldest unread is the one after it
        db.set_article_read(oldest, true).unwrap();

        let (mut app, _) = RssApp::new(db.clone(), false);
        let _ = app.update(super::Message::SelectFilter(super::ActiveFilter::All));
        if !app.unread_first {
            let _ = app.update(super::Message::ToggleUnreadFirst);
        }
        assert!(app.articles.iter().all(|a| a.id != second_oldest), "past the first page");

        let _ = app.update(super::Message::JumpToOldestUnread);
        assert_eq!(app.selected_article_id, Some(second_oldest));
        assert_eq!(app.open_article.as_ref().map(|a| a.id), Some(second_oldest));
        assert!(app.articles.iter().any(|a| a.id == second_oldest));
    }

    /// A story read beyond the first page stays shown on reload, even though
    /// Unread first puts it past the page now
    #[tokio::test]
    async fn read_stories_past_the_page_stay_shown() {
        let db = crate::db::Database::open_in_memory().unwrap();
        let feed = db.add_or_update_feed("https://t.example/rss", "T", None, None, None).unwrap();
        for n in 0..super::ARTICLE_PAGE_SIZE {
            let hash = format!("story-{}", n);
            db.upsert_article(feed, None, &hash, &hash, None, None, None, None, None, None, None).unwrap();
        }
        let (mut app, _) = RssApp::new(db.clone(), false);
        let _ = app.update(super::Message::SelectFilter(super::ActiveFilter::All));
        if !app.unread_first {
            let _ = app.update(super::Message::ToggleUnreadFirst);
        }
        let first = app.articles[0].id;
        let _ = app.update(super::Message::SelectArticle(first));
        // One more story pushes the read one past the page in the database
        db.upsert_article(feed, None, "late", "late", None, None, None, None, None, None, None).unwrap();
        app.reload_data();
        assert_eq!(app.articles.len(), super::ARTICLE_PAGE_SIZE + 1);
        assert_eq!(app.articles[1].id, first);
    }

    /// A tagged story is shown in its tag instead of its folder, and
    /// correcting it from the reader moves it, keeping it open.
    #[tokio::test]
    async fn tagged_stories_leave_their_folder_for_the_tag() {
        use shreader_tags::store;
        let db = crate::db::Database::open_in_memory().unwrap();
        let folder = db.create_folder("Tech").unwrap();
        let feed = db.add_or_update_feed("https://t.example/rss", "T", None, None, Some(folder)).unwrap();
        for n in 0..4 {
            let hash = format!("story-{}", n);
            db.upsert_article(feed, None, &hash, &hash, None, None, None, None, None, None, None).unwrap();
        }
        let ids: Vec<i64> = db.get_articles(&Default::default()).unwrap().iter().map(|a| a.id).collect();
        let tag = db.with_conn(|c| {
            let tag = store::create_tag(c, "Promotions").unwrap();
            store::set_folder_tag(c, folder, tag, true).unwrap();
            store::set_label(c, ids[0], tag, Some(true), store::Source::Trainer).unwrap();
            store::sort_into_tags(c).unwrap();
            tag
        });

        let (mut app, _) = RssApp::new(db.clone(), false);
        assert_eq!(app.active_filter, super::ActiveFilter::Folder(folder));
        assert_eq!(app.articles.len(), 3);
        assert!(app.articles.iter().all(|a| a.id != ids[0]));
        assert_eq!((app.folders[0].unread_count, app.folders[0].total_count), (3, 3));
        assert_eq!(app.stats.1, 3, "All Stories leaves it out too");
        assert_eq!(app.tag_views.len(), 1);
        assert_eq!((app.tag_views[0].name.as_str(), app.tag_views[0].unread_count), ("Promotions", 1));

        // Reading it there counts against the tag, not the folder
        let _ = app.update(super::Message::SelectFilter(super::ActiveFilter::Tag(tag)));
        assert_eq!(app.articles.iter().map(|a| a.id).collect::<Vec<_>>(), [ids[0]]);
        let _ = app.update(super::Message::SelectArticle(ids[0]));
        assert_eq!(app.tag_views[0].unread_count, 0);
        assert_eq!(app.folders[0].unread_count, 3);

        // "Not in Promotions": back in its folder, still open, and remembered
        let _ = app.update(super::Message::CorrectTag(ids[0], tag, false));
        assert!(app.articles.is_empty());
        assert_eq!(app.open_article.as_ref().map(|a| a.id), Some(ids[0]));
        assert_eq!(db.with_conn(|c| store::label(c, ids[0], tag)).unwrap(), Some(false));
        assert_eq!(app.folders[0].total_count, 4);

        // "Move to Promotions" on a story in the folder
        let _ = app.update(super::Message::SelectFilter(super::ActiveFilter::Folder(folder)));
        let _ = app.update(super::Message::SelectArticle(ids[2]));
        let _ = app.update(super::Message::CorrectTag(ids[2], tag, true));
        assert_eq!(app.articles.len(), 3);
        assert_eq!(app.tag_views[0].total_count, 1);
        assert_eq!(app.open_article.as_ref().map(|a| (a.id, a.tag_id)), Some((ids[2], Some(tag))));

        // Marking the folder read (its menu) leaves the tag's story alone
        let tag_unread = app.tag_views[0].unread_count;
        let _ = app.update(super::Message::SetFolderRead(folder, true));
        assert_eq!(app.folders[0].unread_count, 0);
        assert_eq!(app.tag_views[0].unread_count, tag_unread);
        let _ = app.update(super::Message::SelectFilter(super::ActiveFilter::Tag(tag)));
        let _ = app.update(super::Message::SetTagRead(tag));
        assert_eq!(app.tag_views[0].unread_count, 0);

        // A tag no folder uses any more goes from the sidebar (and its view)
        db.with_conn(|c| store::set_folder_tag(c, folder, tag, false)).unwrap();
        sorted(&mut app, Ok(0));
        sorted(&mut app, db.with_conn(|c| store::sort_into_tags(c)).map_err(|e| e.to_string()));
        assert!(app.tag_views.is_empty());
        assert_eq!(app.active_filter, super::ActiveFilter::All);
        assert_eq!(app.articles.len(), 4);

        // Deleting from its right-click menu, keeping its answers and model
        db.with_conn(|c| {
            store::set_folder_tag(c, folder, tag, true).unwrap();
            store::sort_into_tags(c).unwrap();
        });
        sorted(&mut app, Ok(1));
        assert_eq!(app.tag_views.len(), 1);
        let _ = app.update(super::Message::OpenTagMenu(tag));
        let _ = app.update(super::Message::AskDeleteTag(tag));
        assert_eq!(app.tag_menu.and_then(|m| m.confirm_delete), Some(2), "two answers: one from the trainer, one here");
        let _ = app.update(super::Message::EscapePressed);
        assert_eq!(app.tag_menu.map(|m| m.confirm_delete), Some(None), "Esc goes back to the menu");
        let _ = app.update(super::Message::DeleteTag { tag_id: tag, keep_training: true });
        assert!(app.tag_views.is_empty() && app.tag_menu.is_none());
        assert_eq!(app.active_filter, super::ActiveFilter::All);
        assert_eq!(app.articles.len(), 4, "its story is back");
        assert_eq!(db.with_conn(|c| store::answer_count(c, tag)).unwrap(), 2);
        // Made again (as in the trainer): back, answers and all; then deleted for good
        let again = db.with_conn(|c| {
            let again = store::create_tag(c, "Promotions").unwrap();
            store::set_folder_tag(c, folder, again, true).unwrap();
            store::sort_into_tags(c).unwrap();
            again
        });
        assert_eq!(again, tag);
        sorted(&mut app, Ok(1));
        assert_eq!(app.tag_views[0].total_count, 1);
        let _ = app.update(super::Message::DeleteTag { tag_id: tag, keep_training: false });
        assert!(app.tag_views.is_empty());
        assert_eq!(db.with_conn(|c| store::answer_count(c, tag)).unwrap(), 0);
        assert_eq!(db.get_articles(&Default::default()).unwrap().len(), 4, "no stories deleted");
    }
}

/// A byte count for people: "850 KB", "4.2 MiB", "58 MiB", "1.3 GiB".
fn format_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= 10.0 * MIB {
        format!("{:.0} MiB", b / MIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else {
        format!("{:.0} KiB", (b / KIB).max(1.0))
    }
}
