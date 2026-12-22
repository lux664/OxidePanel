//! Every help topic: the one place help text lives. The Help page, the "?"
//! in page headers and the main search all read this table.
//!
//! Adding one: `docs/ADDING_A_PAGE.md`, "The page's help topic". Check every
//! sentence against the code; plain language first, detail second.

use op_core::PageId;

/// One question and its answer.
pub struct Topic {
    /// Unique, dotted, starting with `help.` (so never a page id).
    pub id: &'static str,
    /// As a person would ask it.
    pub question: &'static str,
    /// One to three plain sentences: what it does, when to change it,
    /// whether it can be undone.
    pub answer: &'static str,
    /// Shown behind "Technical detail".
    pub detail: Option<&'static str>,
    /// Words a person might search for that the texts do not hold.
    pub words: &'static [&'static str],
    /// The page it belongs to; `None`: OxidePanel as a whole.
    pub page: Option<PageId>,
}

/// The topic the page draws the keyboard shortcuts under.
pub const SHORTCUTS: &str = "help.shortcuts";

const fn general(
    id: &'static str,
    question: &'static str,
    answer: &'static str,
    detail: Option<&'static str>,
    words: &'static [&'static str],
) -> Topic {
    Topic {
        id,
        question,
        answer,
        detail,
        words,
        page: None,
    }
}

const fn on(
    page: &'static str,
    id: &'static str,
    question: &'static str,
    answer: &'static str,
    detail: Option<&'static str>,
    words: &'static [&'static str],
) -> Topic {
    Topic {
        id,
        question,
        answer,
        detail,
        words,
        page: Some(PageId::new(page)),
    }
}

pub static TOPICS: &[Topic] = &[
    // ------------------------------------------------ OxidePanel as a whole
    general(
        "help.search",
        "How do I find a setting?",
        "Start typing, in your own words. The arrow keys pick a result and Enter opens it. The \
         label on the right says where it opens: a name from the sidebar is a page in OxidePanel, \
         and a label such as Windows Settings or Control Panel means the Windows page.",
        Some(
            "Settings that OxidePanel has no page for can still be found here and open in Windows. \
             Small typing mistakes and common abbreviations are understood.",
        ),
        &["search box", "results", "opens in Windows"],
    ),
    general(
        "help.instant",
        "Do I have to save my changes?",
        "No. Switches and lists take effect as soon as you use them; a form, such as an IPv4 \
         address, has its own button. After a change a short message offers Undo where it can be \
         undone, and Undo history keeps the list.",
        None,
        &["apply", "save button", "take effect"],
    ),
    general(
        "help.confirm",
        "When does OxidePanel ask before it changes something?",
        "Before uninstalling an app, forgetting a Wi-Fi network or repairing a broken IPv4 setup, \
         because those cannot be undone. It also asks before a variable for all users is deleted, \
         or Path, PATHEXT, TEMP or TMP is changed for all users, because a mistake there affects \
         every account.",
        Some(
            "Those changes to variables can be undone from Undo history. Flushing the DNS cache \
             cannot be undone and does not ask: Windows simply looks the names up again.",
        ),
        &[
            "confirmation",
            "are you sure",
            "cannot be undone",
            "warning",
        ],
    ),
    general(
        "help.admin",
        "Why does Windows ask for administrator permission?",
        "Some settings belong to the whole PC, and Windows lets only an administrator change them. \
         OxidePanel asks when you make the first such change, then not again until you quit it. If \
         you say no, nothing is changed.",
        Some(
            "OxidePanel itself never runs with administrator rights. The permission starts a second \
             program, oxidepanel-helper.exe, which accepts only a fixed list of changes and stops \
             when OxidePanel quits. If it stops earlier, the next administrator change asks again.",
        ),
        &["UAC", "elevation", "helper", "prompt", "rights"],
    ),
    general(
        "help.publisher",
        "Why does the permission prompt say “Unknown publisher”?",
        "OxidePanel's programs are not digitally signed yet, so Windows cannot say who made them. \
         For a setting you have just changed here, the prompt names oxidepanel-helper.exe. If \
         it comes unexpectedly, choose No: nothing is changed.",
        None,
        &["unsigned", "signature", "certificate", "UAC", "safe"],
    ),
    general(
        "help.portable",
        "What can't a portable copy do?",
        "It cannot make administrator changes, because other programs \
         could swap files in an ordinary folder. Settings for your own account work as usual. For \
         the rest, install OxidePanel with its setup program.",
        Some(
            "OxidePanel checks that its programs, and every folder above them, can be changed only \
             by administrators. If not, it does not start the helper.",
        ),
        &[
            "zip",
            "install",
            "installed version",
            "protected folder",
            "USB stick",
        ],
    ),
    general(
        "help.private",
        "Does OxidePanel send anything about me?",
        "No. It collects nothing and makes no connections of its own, not even to look for \
         updates. Windows may use the network for something you ask for here, such as joining a \
         Wi-Fi network or setting the clock.",
        Some(
            "Settings, your own themes and a log are kept in %APPDATA%\\OxidePanel, undo history in \
             %LOCALAPPDATA%\\OxidePanel, and the helper's record of administrator changes in \
             %ProgramData%\\OxidePanel.",
        ),
        &["privacy", "telemetry", "tracking", "data", "internet"],
    ),
    general(
        SHORTCUTS,
        "Which keyboard shortcuts are there?",
        "These keys work in OxidePanel's window. In a text field, the usual editing keys work too.",
        None,
        &["keys", "hotkeys", "keyboard", "F1"],
    ),
    // --------------------------------------------------------------- Network
    on(
        "network.overview",
        "help.ip-address",
        "Should I set the IP address myself?",
        "Usually not: Automatic (DHCP) lets your router hand out addresses. A manual address helps \
         when other devices must always find this PC in the same place. It can be undone, unless \
         the page says the adapter needs a repair.",
        Some(
            "Needs an administrator. A repair removes gateway routes left from an earlier manual \
             setting, which is why it cannot be undone; the page asks first.",
        ),
        &["static ip", "dhcp", "ipv4", "gateway"],
    ),
    on(
        "network.overview",
        "help.network-type",
        "Should my network be public or private?",
        "Choose Private at home or at work, where you trust the other devices and want to share \
         files or printers. Choose Public everywhere else: Windows then hides this PC from the \
         others. You can change it back at any time.",
        Some("Needs an administrator. On a domain network, Windows decides the type itself."),
        &["network category", "sharing", "discoverable", "firewall"],
    ),
    on(
        "network.dns",
        "help.dns",
        "Should I change my DNS servers?",
        "DNS turns a name such as example.com into an address. Automatic uses the servers your \
         network suggests, which is fine for most people. Pick others if names are slow to open or \
         you want lookups encrypted; it can be undone.",
        Some(
            "The choice is per adapter and needs an administrator. DNS over HTTPS is available with \
             Cloudflare, Google and Quad9. Flushing the cache makes Windows look names up again.",
        ),
        &[
            "cloudflare",
            "google",
            "quad9",
            "doh",
            "1.1.1.1",
            "encrypted",
        ],
    ),
    on(
        "network.proxy",
        "help.proxy",
        "Do I need a proxy?",
        "Only if your school, your workplace or a program tells you to use one. It is set for your \
         account and applies at once. If web pages stop loading after a change, undo it.",
        Some(
            "If your organisation sets a proxy for this PC, a change here is saved but Windows \
             ignores it.",
        ),
        &["pac", "wpad", "setup script", "no internet"],
    ),
    on(
        "network.wifi",
        "help.wifi",
        "What happens when I forget a Wi-Fi network?",
        "Windows removes it with its saved password and no longer joins it by itself. You need the \
         password to join again, so the page asks first, and it cannot be undone.",
        Some("The page lists saved networks. Joining a new one stays in Windows Settings."),
        &["remove", "saved password", "wireless"],
    ),
    on(
        "network.hosts",
        "help.hosts",
        "What is the hosts file for?",
        "It is a short list of names and addresses that this PC checks before it asks a DNS server. \
         Use it to point a name at a certain address, for example a test server. Adding and \
         removing entries can be undone.",
        Some(
            "Changing it needs an administrator. If the file changed after the page read it, the \
             page reads it again instead of overwriting it.",
        ),
        &["block a site", "localhost", "etc"],
    ),
    // ------------------------------------------------------------------ Apps
    on(
        "apps.installed",
        "help.uninstall",
        "Can I undo an uninstall?",
        "No. OxidePanel asks first and then removes the app the way Windows does; to get it back, \
         install it again. When you remove a Store app, its data goes with it.",
        Some(
            "Desktop apps run their own uninstaller, which may show its own steps or ask for \
             administrator approval.",
        ),
        &["remove program", "delete app", "programs and features"],
    ),
    on(
        "apps.startup",
        "help.startup",
        "Which startup apps can I turn off?",
        "Any app you do not need right after signing in. Turning it off deletes nothing: the app \
         still works when you open it, and you can turn it back on here.",
        Some(
            "Entries for all users and scheduled tasks need an administrator. Startup entries of \
             Store apps are changed in Windows Settings.",
        ),
        &["autostart", "slow sign-in", "slow boot", "task manager"],
    ),
    on(
        "apps.services",
        "help.services",
        "Is it safe to stop a service?",
        "Only if you know what it does, because apps and other services may need it. Select a \
         service to read its description. Starting, stopping and the start type can be undone, \
         and core Windows services are locked.",
        Some(
            "Most changes need an administrator. A service that another running service needs is \
             not stopped.",
        ),
        &[
            "background service",
            "disable",
            "dependencies",
            "services.msc",
        ],
    ),
    // ---------------------------------------------------------------- System
    on(
        "system.power",
        "help.power",
        "Should this PC sleep or hibernate?",
        "Sleep wakes quickly but uses a little power. Hibernate saves your work to the disk and \
         uses none, but takes longer to start. Set the times on the Power page; they apply at once \
         and can be undone.",
        Some(
            "Turning hibernation off removes its file, hiberfil.sys. Hibernation and Fast Startup \
             need an administrator; the power mode slider stays in Windows Settings.",
        ),
        &["battery", "screen off", "lid", "fast startup", "power plan"],
    ),
    on(
        "system.env",
        "help.variables",
        "What are environment variables?",
        "Named values that programs read, such as Path, the list of folders Windows searches for \
         programs. Change one when a program's instructions tell you to. It can be undone; \
         programs that are already running keep the old value.",
        Some(
            "Your own variables need no administrator, those for all users do. Values that look \
             like passwords or keys stay hidden until you show them, and variables that Windows \
             defines are read only.",
        ),
        &["path", "env", "temp", "java_home"],
    ),
    on(
        "system.info",
        "help.system",
        "Where do I find the details of this PC?",
        "On the System page: its name, Windows version, processor, memory, graphics, drives and \
         devices with problems. The page only shows them; Copy all is handy when someone helps \
         you.",
        None,
        &[
            "specs",
            "ram",
            "windows version",
            "computer name",
            "support",
        ],
    ),
    // -------------------------------------------------------------- Personal
    on(
        "personal.colours",
        "help.dark-mode",
        "How do I switch Windows to dark mode?",
        "Choose Dark on the Colours and theme page: Windows and the apps that follow it change at \
         once, and it can be undone. OxidePanel follows too, unless you gave it its own look on \
         the Appearance page.",
        None,
        &["light mode", "night", "accent", "wallpaper"],
    ),
    on(
        "personal.datetime",
        "help.clock",
        "Why does my clock show the wrong time?",
        "Most often the time zone is wrong or automatic time is off. Both are on the Date and time \
         page and can be undone.",
        Some(
            "Setting the time automatically needs an administrator. Setting the clock by hand stays \
             in Windows.",
        ),
        &["time zone", "daylight saving", "summer time", "sync"],
    ),
    on(
        "personal.region",
        "help.formats",
        "How do I change how dates and numbers look?",
        "Pick a regional format, or change single patterns such as the short date or the decimal \
         symbol. The preview shows the result, and each change can be undone.",
        Some("The reset puts every pattern back to the defaults of the chosen region."),
        &[
            "24-hour clock",
            "currency",
            "metric",
            "first day of the week",
        ],
    ),
    on(
        "personal.accounts",
        "help.accounts",
        "Can I add or change accounts here?",
        "No. The page shows who can sign in to this PC and whether you are an administrator. Its \
         links open the Windows pages for adding accounts and changing sign-in options.",
        None,
        &["user", "password", "pin", "family", "standard user"],
    ),
    // --------------------------------------------------------------- Devices
    on(
        "devices.input",
        "help.pointer",
        "How do I make the mouse pointer faster or slower?",
        "Move the pointer speed slider on the Mouse and keyboard page. You feel the difference at \
         once, and it can be undone.",
        None,
        &[
            "mouse speed",
            "sensitivity",
            "acceleration",
            "double-click",
            "scroll",
        ],
    ),
    on(
        "devices.sound",
        "help.app-volume",
        "Can I make one app quieter than the others?",
        "Yes, while it plays: apps that use sound are listed on the Sound page, each with its own \
         volume. Changes apply at once and can be undone.",
        Some("Which speakers an app uses is chosen in Windows Settings."),
        &["mixer", "loud", "mute", "speakers", "microphone"],
    ),
    on(
        "devices.display",
        "help.display",
        "What if the screen goes black after a change?",
        "Wait. A change that could blank a screen is put back by itself unless you \
         choose Keep changes.",
        None,
        &["resolution", "refresh rate", "monitor", "revert"],
    ),
    on(
        "devices.printers",
        "help.printer",
        "Why does my default printer keep changing?",
        "Windows can be set to use the printer you used last. Choose a default on the Printers \
         page: that turns this off, and it can be undone.",
        None,
        &["print", "wrong printer"],
    ),
    on(
        "devices.bluetooth",
        "help.bluetooth",
        "How do I pair a Bluetooth device?",
        "In Windows Settings; the Paired devices page has the link. The page itself only shows \
         whether Bluetooth is on and what is paired.",
        None,
        &["headphones", "connect", "wireless"],
    ),
    // ------------------------------------------------------------ OxidePanel
    on(
        "app.appearance",
        "help.look",
        "How do I change the way OxidePanel looks?",
        "Pick a theme on the Appearance page: Glass, Graphite or Console. Glass can be light, dark \
         or follow Windows; Graphite and Console are always dark. It applies at once, can be \
         undone, and changes only OxidePanel.",
        None,
        &["glass", "graphite", "console", "font", "density", "accent"],
    ),
    on(
        "app.appearance",
        "help.theme-files",
        "Can I make my own theme?",
        "Yes. A theme is a small text file: put it in the theme folder, press Reload on the \
         Appearance page and pick it from the list.",
        Some(
            "Files end in .toml and live in %APPDATA%\\OxidePanel\\themes. A theme names only what it \
             changes; the rest comes from Glass. A file with a mistake is listed with its error.",
        ),
        &["custom theme", "toml", "colours", "skin"],
    ),
    on(
        "app.background",
        "help.tray",
        "Can OxidePanel stay ready in the background?",
        "Yes, but that is off until you want it. The Behaviour page has switches to keep it \
         running with an icon in the notification area, to open it with a shortcut from any \
         program, and to let the close button hide it.",
        Some(
            "The shortcut and the close button switch need background mode. While its window is \
             hidden, OxidePanel does no work.",
        ),
        &["tray icon", "hotkey", "global shortcut", "minimise"],
    ),
    on(
        "app.background",
        "help.redirect",
        "Can OxidePanel replace Control Panel?",
        "Not yet. A later version can, if you switch it on. Until then the two work side by side: \
         Control Panel opens as before, and OxidePanel opens Windows' page for a setting it has \
         no page for.",
        None,
        &["takeover"],
    ),
    on(
        "app.history",
        "help.undo",
        "How do I undo a change?",
        "Open Undo history and choose Undo next to it. The list holds what you changed with \
         OxidePanel, newest first, and says when something cannot be undone. If the setting has \
         changed since, undo leaves the newer value alone.",
        Some(
            "The list is kept in %LOCALAPPDATA%\\OxidePanel\\journal; the helper keeps its own record \
             of administrator changes in %ProgramData%\\OxidePanel. Undoing a change to the whole \
             PC may ask for administrator permission.",
        ),
        &["redo", "revert", "go back", "mistake", "journal"],
    ),
    on(
        "app.gallery",
        "help.gallery",
        "What is the Controls gallery for?",
        "It shows every button, list and switch OxidePanel is built from, to check how a theme \
         looks. Its controls are samples and change nothing on your PC.",
        None,
        &["samples", "theme preview"],
    ),
    on(
        "app.help",
        "help.tour",
        "Can I see the welcome tour again?",
        "Yes, with the button at the top of this page.",
        None,
        &["first start", "introduction", "welcome"],
    ),
];
