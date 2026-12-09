# Salutations — Spec

Oct 18, 2026 · @AJ · revised Oct 19, 2026

## Overview

Salutations (`net.dunevent.Salutations`) is a small GTK4/libadwaita IMAP mail client in Rust that uses GNOME Online Accounts for accounts and Evolution Data Server's Camel library as its mail engine. It does a few things reliably, and its read-state setting does exactly what it says.

**Goals**

- Accounts come only from GNOME Online Accounts; no in-app account setup.
- Reliable IMAP sync, offline cache and search, delegated to Camel rather than reimplemented.
- Runs in the background with notifications and an unread count.
- Mail is marked read automatically only as the user's setting says, and never by scrolling; explicit Mark Read and Mark Unread are always available.
- PGP signing and encryption with the user's existing GnuPG keyring.
- Adaptive from Linux phones (Phosh) to desktop; distributed as a Flatpak.

**Non-goals**

- Protocols other than IMAP/SMTP (no POP3, JMAP, Exchange or Microsoft Graph).
- A unified inbox across accounts.
- Calendar, tasks or contact editing; Salutations reads contacts for recipient completion and can add a name and address as a new contact, but editing happens in GNOME Contacts.
- S/MIME, mail filters and rules, or in-app account configuration in v1.
- Sharing sync settings with another mail client on the same EDS accounts; Salutations assumes it is the only one.

## Requirements

v1 ships when every Must row works on a real IMAP account added through GNOME Online Accounts.

| ID | Requirement | Priority | Provided by |
| --- | --- | --- | --- |
| R1 | Mail accounts are read from GNOME Online Accounts, including OAuth2 tokens; added, removed and disabled accounts appear without a restart | Must | EDS `ESourceRegistry` + GOA |
| R2 | IMAP only, with SMTP for sending | Must | Camel IMAPX + SMTP providers |
| R3 | Each account has its own folder tree and inbox; no unified inbox | Must | Camel stores |
| R4 | "Mark messages as read" is one choice: Immediately, After 2 Seconds (default), After 5, 10 or 30 Seconds, Custom (any number of seconds), or Never. The timer starts when a message is shown in the reading pane and is cancelled if the selection changes first. Never means never. Scrolling and multi-selection never mark mail read | Must | Salutations |
| R5 | Explicit Mark Read / Mark Unread for one or many messages: in the message view's menu, in selection mode, and with the M key | Must | Camel flags |
| R6 | Keeps running with no window; starts at login if the user allows it | Must | `GApplication` hold + Background portal |
| R7 | A notification per new message (sender, subject), grouped when several arrive at once | Must | `GNotification` |
| R8 | Unread count shown as a launcher badge where the shell supports it, and in the window title | Should | Unity `LauncherEntry` D-Bus API |
| R9 | Search by sender, recipient, subject and body, in one folder or across an account | Must | Camel folder search + IMAPX server search |
| R10 | Compose in plain text, or in Markdown sent as HTML (`multipart/alternative`, Markdown source as the plain-text part); WYSIWYG HTML editing after v1 | Must | Salutations + Camel MIME |
| R11 | Recipient completion from EDS address books, including GOA-synced ones | Must | `libebook` |
| R12 | PGP/MIME sign and encrypt on send; verify and decrypt on read; the signing key is chosen per account and actually used | Must | Camel GPG context + GnuPG |
| R13 | Remote content in HTML mail is blocked by default, with allow for this message, always for this sender, and always for this sender's domain | Must | WebKitGTK policy |
| R14 | Deletes and moves stick: they run on the server at once, and undo is a reverse move, so no message reappears later | Must | Salutations + Camel |
| R15 | Attachments: open, save, and add when composing | Must | Camel MIME + file portal |
| R16 | Messages that fail the sender's DMARC check, as recorded by the user's provider, are flagged in the message view | Should | `Authentication-Results` header |

## Architecture

Salutations is the UI and policy layer; Camel and the EDS client libraries run in its process and do the mail work, talking to the host's GOA, GnuPG and portals.

&#91;embedded content: architecture · app, EDS, host services\]

The accented read-state logic and the send queue are the only parts with mail behaviour of their own; sync, accounts, contacts and crypto all run through EDS.

## Subsystems

Each subsystem is a thin Rust layer over an EDS or GNOME component; Salutations owns the UI, the read-state policy and the glue.

### Accounts

- Enumerate `ESource`s with the Mail Account extension from `ESourceRegistry`; follow `source-added`, `source-removed` and `source-changed`.
- GOA-backed sources carry their OAuth2 credentials; Camel requests tokens through the registry, so Salutations never stores secrets.
- An account whose GOA mail toggle is off is hidden.

### Session, sync and folders

- One `CamelSession` subclass owns all stores; its data and cache directories live in the app's XDG dirs.
- Each account opens a `CamelIMAPXStore`. Push comes from Camel's IDLE and, where the server has it, NOTIFY, which also announces changes in other folders.
- Besides push, each account is checked on its own interval: "Check for new mail" in Preferences → Accounts, with Every 5 Minutes, Every 15 Minutes (default), Every 30 Minutes, Every Hour, Custom (minutes) and Never. It is stored in the account's EDS Refresh extension.
- Every account is also synced when the network comes back (at most once per 30 s, and not before its first sync) and when the computer wakes (logind's PrepareForSleep), since push stops with a dropped connection. Both first end any sync in progress and drop the connection without logging out, since sleep or a network change can leave its socket dead.
- Connecting and listing folders each give up after 45 s, so a dead connection cannot hold an account in "syncing" while later syncs wait on it.
- A failed sync (other than a refused sign-in, which waits for the user) is retried after 30 s, 1 min, 2 min, then every 5 min until one succeeds, but never further apart than the account's check interval in effect (the metered one on a metered connection); with Never, retries stop after the 5-minute step. Without a network no retry is scheduled; the network's return syncs instead. A connection Camel reports lost after a good sync is restored 5 s later.
- Push check (agreed 2026-10-25): Camel's 29-minute IDLE restart does not notice a connection that went silent (tested: still stuck 41 minutes after the drop). While push is on and the account is not paused, INBOX is refreshed every 15 minutes, or every 30 on a metered connection, skipped when a sync ran within that time. In testing, the check made Camel open a fresh connection and the mail missed meanwhile arrived; a check that fails drops the connection and syncs again.
- A sync asked for while one runs starts when it ends.
- Every sync fetches headers and flags for all messages in each open folder; bodies are fetched when a message is opened unless the folder is synced for offline use.
- Offline sync per account: "All messages" or "Specific folders", mapped to Camel's account-wide `stay-synchronized`. With "Specific folders", INBOX is always synced and other folders are chosen individually (Camel's per-folder `offline-sync`).
- Offline sync is limited to a rolling window: last week, last month, last 90 days, last year or all time (Camel's `limit-by-age`, `limit-unit`, `limit-value`). An account Salutations has not configured before gets "Specific folders" (INBOX only) and the last 90 days.
- With one account its settings are on Preferences → Accounts; with more, Accounts lists them and each account has its own page (sync, notifications, aliases, signature, default format). The settings are, per account: "Download from", "Download messages in" (All Folders or Specific Folders) and, for specific folders, "Folders", a list with a switch each (INBOX always on).
- After every sync and after any change to these settings, a background run refreshes each synced folder and downloads its bodies within the window; Camel also downloads new mail in open synced folders as it arrives.
- The same run removes what the settings no longer ask for: all downloaded bodies of a folder that stopped being synced, and the bodies of synced messages sent before the window. The first run of a session and a run after a settings change check every message; later runs check only messages that crossed the window's edge since the previous run. Camel's own lazy cache expiry stays in place.
- Metered connections (GNOME's network monitor; in the sandbox, its portal): indented child rows "On metered connections" under "Check for new mail" and under "Download from", each with the parent's choices plus "Same as above" (default); their Custom rows are indented a level further and start from the parent's value. Push is unchanged. A metered window limits what is downloaded and never deletes: bodies already downloaded outside it stay, and the normal window's downloads and pruning resume when the connection stops being metered. The metered "Download from" row offers nothing wider than the row above it (Custom is capped at its days; with Never above, only "Same as above" and Never). Narrowing the row above below the metered choice sets the metered row to an explicit copy of the new value. A wider value from elsewhere still downloads only the normal window. These settings, Never and the power-save switch are kept in Salutations' settings file (group `sync:<account>`), not in EDS.
- "Download from" Never downloads nothing ahead of opening and deletes nothing; the window in EDS is kept for when another choice is made.
- Camel downloads new arrivals and, on going online, the whole account by the EDS window. Salutations holds those downloads (it cancels Camel's jobs as they start, recognized by their messages) whenever another rule applies: paused, Never, or a metered window. Under a metered window, new INBOX messages are downloaded by that window as they arrive; other folders wait for the next sync.
- Power saver (GNOME's power profile monitor; in the sandbox, its portal): an indented "Pause in power save mode" switch under "Check for new mail" (below its metered row), off by default. While Power Saver is on, a paused account does nothing on its own: no push (the connection is closed and Camel's IDLE setting is held off in memory, never saved), no sync at launch, interval checks, retries, syncs on wake or network return, or offline downloads. Changing push while paused applies when the pause ends. Opening a message still downloads it, remote content follows the allow lists, and the account's refresh button still syncs. When Power Saver ends, each paused account syncs once and resumes. While the open folder's account is paused, a full-width banner over the message list reads "Syncing is paused for power save mode" with a Preferences button that opens that account's settings; it cannot be dismissed.
- "Download from" offers Last Week, Last Month, Last 90 Days, Last Year, Custom (days), All time and Never. A window set elsewhere in months or years that is not a preset is listed as an entry of its own.

### Preferences
- Agreed 2026-10-25: all interface text, in Preferences and everywhere else, is in sentence case: only the first word and proper nouns are capitalized ("Check for new mail", "Same as above", "Move to folder…"). Proper nouns include Online Accounts, Salutations, Autocrypt and Markdown, and folder names when they name the folder (Inbox, Trash, Drafts, Sent, Junk, Archive: "Move to Trash", "No Archive folder").

- Every setting with presets uses one row: the presets, "Custom" before the last ("off") choice, and a number row shown only while Custom is selected. The number row is drawn as the row's child, with the shading of an expander row's children and an indented label. A value that is not a preset opens as Custom with its own number, so the dialog never shows a value other than the one in use.
- The dialog's height is fixed when it opens, from the main window's: all of it up to 685 px, 685 px from 686 to 720 px, and 95% above that. Pages scroll inside it; it never resizes between pages or as rows appear. Camel writes a preview for every message whose body it downloads; older messages get one from the server's IMAP PREVIEW, where supported, or when opened.
- These settings live in the account's EDS source and are written directly, since Salutations is the only client.
- Folder tree from `camel_store_get_folder_info`; unread counts from folder summaries, shown blank while a server has not reported one.
- Startup shows each account's cached folder tree and opens the first account's INBOX from Camel's summaries before connecting; the connection and refresh follow in the background, shown by the sync button.
- Each sync lists the folders once. The special folders (Sent, Drafts and so on) are saved per account and checked against the server once per session, after the open folder is refreshed.

### Message list

- A message marked high importance shows a red "!" right of its date; a thread row shows it when any message in the thread is marked. Camel keeps up to three headers of the user's choosing in its summaries (the `camel-message-info-user-headers` key of `org.gnome.evolution-data-server`); Salutations adds `Importance` and `X-Priority` there at startup, keeping any names already in it and adding nothing when it holds three. Only messages fetched after that carry them; older ones show the mark in the message view only. Outside the Flatpak the key is shared with Evolution, where the names only add optional columns.
- The sort menu's choices (Newest or Oldest First, Group by Thread) are saved and apply to every folder.
- Hover actions (built 2026-10-30): with a mouse or touchpad, the row under the pointer shows Mark as read or unread, Star or Unstar, Archive and Trash as small flat buttons near its top right corner, with no background of their own and 14 px clear of the right edge, where the overlay scrollbar widens under the pointer and covered the rightmost button (2026-11-07). The row under them is hidden and its text fades out over the 32 px before them, so a long sender name does not run under the buttons; the row's other lines are untouched. They act on that row's messages (a thread row: the whole thread), whatever is selected, without opening it, and work like the header bar's buttons (Trash in Trash deletes for good, after confirmation). Not shown for touch or in selection mode; Archive is left out in the Archive folder.
- Filter (built 2026-10-30): a funnel button left of the sort button, with All messages, Unread, Starred and With attachments. It shows in the accent colour while a filter is on. Grouped by thread, a thread is listed whole when any of its messages passes. Messages that passed stay listed until the filter changes, so reading a message under Unread does not take it away; new mail that passes appears. When nothing passes, the list says so ("No unread messages") with a "Show all messages" button. Opening another folder goes back to All messages; the button is unavailable while search results are shown, which the filter does not apply to.
- One `GListModel` per open folder, backed by `CamelFolderSummary`; a threaded list by default (`CamelFolderThread`), a flat newest-first list as an option.
- Opening a message only starts the R4 timer; selection mode and scrolling change no flags.
- Delete, move and archive within an account are queued (built 2026-10-30): the rows leave the list and search results at once, the next message opens, the toast shows and the folder's unread count drops; the server is asked in the background, one job at a time per account, in the order asked. Consecutive jobs with the same source and destination go to the server as one move. A job that fails brings its rows back, unread again where the action had marked them read, with "Cannot move N messages: reason"; later jobs still run. There is no offline journal: offline, jobs fail. Trash, Delete permanently (after its confirmation; moved to Trash, then expunged), Archive, Junk, Not junk, Restore and Move use the queue; a move to another account is not queued and keeps "Moving N messages to…", since each message is downloaded and uploaded again. Delete is a move to Trash. IMAPX does not report the moved copies' UIDs, so they are found in the destination's summary, which IMAPX updates from the server's COPYUID answer.
- Undo (R14): jobs not started yet are dropped and their rows come back with no server traffic; a running job is waited for; finished ones are moved back. The batch's first message is then opened again.
- Message actions (keys and buttons) apply to the message being loaded when there is one, so Delete pressed again while the next message loads deletes that one.
- Quitting, or closing the window when not running in the background, waits for the queue: a dialog "Finishing N actions…" counts down, with "Quit now", which drops the jobs not started (their messages stay where they were). With the window hidden there is nothing to show it on, and the queue gets 30 seconds.
- One undo toast at a time: each new action replaces the toast instead of queueing, and repeated actions of the same kind merge into it ("3 messages moved to Trash"). Its Undo reverses everything it describes.
- Ctrl+Z reverses the last action even after its toast is gone, back through the session's actions in order.
- Permanent deletes (Shift+Delete, deleting from Trash, or deleting on an account without Trash) always ask for confirmation and have no undo. Outside Trash the messages are moved to Trash and expunged there, because IMAPX moves flagged-deleted messages to a real Trash folder instead of expunging them.
- No action on a thread asks first (decided 2026-10-25): selection mode never asked, and with the context menu gone only dragging a thread did. The "Thread management" preference is removed; Undo covers mistakes.
- After the shown message is moved or deleted, the next message in the list opens (the previous one at the end); on a phone the list comes back.

### Message viewer

- WebKitGTK 6 web view with JavaScript off, remote loads blocked and links opened through the URI portal.
- Plain-text parts rendered as escaped, wrapped text in the interface font, or in monospace when the user turns on "Use monospace font for plain-text messages".
- Quotes: a run of `>` lines longer than three lines, or an outermost `<blockquote>` with more than 240 characters of text, is folded under a "Show quoted text" bar that opens and closes it (HTML `<details>`, so no JavaScript). Shorter quotes stay visible, dimmed with a side bar.
- Plain text, HTML that declares dark support (a `color-scheme` meta tag or CSS property), and HTML that sets no colours follow the light or dark theme. All other HTML is shown on white, since its colours were chosen against white; backgrounds a message sets are always kept.
- Layout (decided 2026-10-27): the headers, banners and attachments sit in their own scrolled area, capped at 400 px, above the web view, which scrolls the body itself. Theme-following pages are drawn on the window's background colour (set on the view and on the page's root), not a transparent view. A web view inside a scrolled window did not scroll by touch, and a transparent view went blank under the GL renderer on the FLX1s. After a light/dark or accent change the page reloads once GTK has restyled, so it takes the new colours.
- Compact header (decided 2026-10-27; scroll-driven version dropped 2026-10-28): a chevron beside the subject collapses the headers to two lines: the subject (ellipsized) with a paperclip and attachment count when there are attachments, then the sender and date, with an expand chevron. Tapping the compact header expands it. The choice is remembered for later messages and launches. While compact, the sender-check banner and signature or encryption warnings and errors stay; the good-signature/encrypted line, attachments, key offer and remote-content banner are hidden and take no space. Nothing follows scrolling: tying a GTK header to the page's scrolling in WebKit's separate process could not be made smooth, so JavaScript is off in the web view again.
- Signature and encryption status shown in a banner above the body.
- Remote-content allow lists for senders and domains are keyed on the From address, as in Thunderbird, Evolution and Geary.
- Links: clicking one opens a dialog showing the full address with its registrable domain in bold (public suffix list), unless "Confirm before opening links" (on by default) is off. When the link text is itself an address on a different registrable domain, a stronger warning ("Link doesn’t go where it says") shows even with that setting off, with Open styled as destructive and Cancel the default.
- A "Remove site tracking" checkbox sits above Cancel and Open; when the link has nothing to remove it is still shown, unavailable, with the tooltip "This link has no known tracking to remove" (changed 2026-11-05). It is checked the first time and keeps the choice last used to open a link; links opened without a dialog follow that choice too. While it is checked, the parameters that will go are shown crossed out and dimmed; a redirect wrapper is shown as the real destination with "Skips the redirect through <host>" below it. Unchecked, the preview shows the address as provided.
- Removal uses Salutations' own parameter list, modelled on Firefox's "Copy link without site tracking" list, and unwraps Google `/url?q=` and Outlook Safe Links redirects; other click-tracking redirects cannot be undone.
- A link's context menu (right-click or long press) offers Open link, Copy link and Copy link without tracking. `mailto:` links open compose without a dialog.
- Sender verification (R16): the topmost `Authentication-Results` header, added by the user's provider on delivery, is read for its DMARC result. Only a failure is shown: a banner "This message may not be from <domain>" and a warning icon in place of the sender's avatar. A pass shows no badge, since phishing domains pass DMARC for themselves, and a missing result shows nothing. Showing only failures also makes a forged header useless to a sender. A button at the end of the From row, the same icon whatever the result, opens a popover with "Signed by" (DKIM domains that passed), "Mailed by" (SPF domain that passed) and the DMARC result. BIMI logos wait for the avatar work after v1.

### Compose and send

- The composer takes the message view's place (the second page on a phone). Selecting a message while composing saves the draft silently, closes the composer and opens the message; the draft stays in Drafts.
- New Message: an accent-coloured icon-and-text button at the bottom of the folder pane; while the pane is hidden (and on a phone), an accent-coloured round floating button at the bottom right of the message list. The new message is from the account whose folder is open.
- Reply, Reply all and Forward are in a toolbar at the bottom of the message view, always shown while a message is open, at most 720 px wide and centered. Their labels show while they fit, kept in this order as space runs short: Reply, then Forward, then Reply all; icons and tooltips stay. Forward is a menu: Inline or As attachment. When replying to an HTML message from an account whose default format is Plain text, Reply and Reply all are menus: Plain text or Markdown.
- Composer: the header bar has only the title. Fields: From (only when the account has aliases; long addresses ellipsize), To, Cc and Bcc (behind a "Cc, Bcc" button), Subject; the labels are as wide as the widest, and a focused field tints its whole row. Attachments follow as tiles (full-color type icon, name, size, remove), collapsed to two rows with "Show all (N more)". Then a toolbar of raised buttons: Format ▾ (Markdown, Plain text), Signature (shown when the account has one), Important ("!"), then Attach at the right. Labels show as space allows, in this order: Attach, Format, Important, Signature. Then the editor, whose colours follow the light or dark style (GtkSourceView's Adwaita and Adwaita-dark schemes). Fields, toolbar and tiles scroll with the text. The bottom bar has Discard at the left, and the protection menu and Send at the right.
- Files dropped anywhere on the composer, fields and editor included, are attached; dropped text is still inserted as text.
- Recipients: To, Cc and Bcc turn an address into a pill on `,` `;` or space after a bare address, on Enter, on choosing a contact and when the field loses focus. A pill shows the name (address in the tooltip) and an ×; an entry that does not parse is a red pill. Tapping a pill puts its text back into the entry in its place; a right click or long press opens the contact menu. Backspace in an empty entry selects the last pill; a second removes it.
- Signature: an edit inside the inserted signature turns the toggle off and leaves the text as ordinary text; turning it on inserts a fresh copy.
- Important adds `Importance: high` and `X-Priority: 1 (Highest)` and is kept in drafts.
- Closing the composer saves the draft silently; Discard deletes it.
- After Send or Discard, a reply or forward returns to the original message while it is still where it was, otherwise to its folder's list; a new message returns to an empty view (on a phone, the list).
- Replies put the new text above the quote, after a block naming the quoted message:

  ```
  --- Previous Message ---
  From: <sender>
  Date: <date>
  Cc: <recipients>          (only when the message had Cc)
  Subject: <subject>

  > quoted text
  ```

  Plain text keeps `>` markers; in Markdown the quote is a `<blockquote>` in the HTML part.
- Formats: "Markdown" (default) or "Plain text", a per-account Default format, overridable per message by the composer's toggle.
- Plain text: `GtkSourceView` with wrapping at 72 columns on send (format=flowed).
- Markdown: rendered to HTML on send, with the Markdown source as the plain-text part. A WYSIWYG editor comes after v1.
- Spell check with libspelling, where the distribution has it.
- Per account: From aliases (stored in the account's EDS identity), signature text, "Include signature by default" (overridable per message), and signature position Below Quotes (default) or Above Quotes. No `-- ` separator is added.
- Keys: Ctrl+N new, Ctrl+R reply, Ctrl+Shift+R reply all, Ctrl+Shift+F forward, Ctrl+Enter send.
- Recipient fields complete from the EDS address books (name, nickname or address; up to 6 matches) as the address after the last comma is typed; ↑/↓ choose, Enter or Tab accept.
- Replies go out from the alias the original was addressed to, when it was addressed to one. Reply all leaves out the account's own addresses; a reply to one's own sent message goes to its recipients.
- Forward Inline copies the original's attachments; As Attachment adds the original as a `message/rfc822` part.
- New-mail notifications have a Reply button, which opens the message and a reply to it.
- Drafts are saved to the account's Drafts folder 30 s after the last edit, at least every 2 minutes while editing continues, and when the composer closes, the window closes or Salutations quits. Each save appends a new copy and deletes the previous one, so saves are spaced out rather than made every few seconds. Opening a message in Drafts opens it in the composer.
- Send goes straight to the SMTP `CamelTransport`, appends to Sent and removes the draft. Sent only ever holds mail the server accepted.
- A send refused because of the message itself (no recipients, an address that does not parse) keeps the composer open with the reason above its fields. Any other failure queues the message as below and closes the composer.
- A message that cannot be sent stays in Drafts, marked as waiting to send. The mark is local to the device, so no other device sends it twice. Its row is italic with "Sending…" or "Not sent, will retry" in place of the preview. Waiting messages are sent after each successful sync of their account, which follows reconnecting and waking. Opening one in the composer takes it out of the queue. The account's sync button does not carry the error yet. There is no Outbox folder.

### Search

- One search box matches sender, recipients, subject and body.
- A scope bar under the search box, outside the scrolling results, chooses This Folder (default), This Account or All Accounts, shortened to Folder, Account and All when the full labels do not fit. While a search spans more than the open folder the list title is "Search", with the account or "All Accounts" as the subtitle. A This Folder search follows the user to another folder.
- Summary matches for the whole scope appear at once. Then each folder in scope is refreshed (a folder never opened has no summary to search) and searched on the server (IMAPX `SEARCH BODY`, one folder at a time per account, accounts in parallel); its matches are added as they return, without duplicates. Each result outside the open folder shows its folder (and account, for All Accounts).
- The search button stays pressed while the search bar is open and shows a spinner instead of its icon while searches run; there is no stop. Changing the text or scope cancels running searches and starts again. No spinner row.
- Single-key shortcuts (M, A, Delete) and Ctrl+Z are handled by the window after the focused widget, so they never take keys typed into a text field.

### Contacts

- Open every enabled address book through `EBookClient`; completion queries on name and email as the user types.
- No contact editing in Salutations; it only adds new contacts (decided 2026-10-27).
- Contact menu: a person in a message's From, To or Cc (shown as links, underlined on hover) opens a menu at the click, tap, right click or long press alike: New message, Add to contacts… (or Show in Contacts when an address book already has the address), Copy address. A touch on a person is taken by Salutations before the label's link handling, which otherwise holds the touch until release and cancels a long press: holding opens the menu without lifting, a tap opens it on release, moving away does neither (2026-11-06). The hold is GTK's own long-press gesture, grouped with the click gesture that claims the touch (delta 93). Delta 90 read GTK's `gtk-long-press-time` as a signed integer, which panicked on every touch; delta 92 fixed that but cancelled its timer on the click gesture's "stopped", which GTK also sends when a press outlasts the double-click time, so holds did nothing. A tap is a release within 16 px of the press. In the composer, clicking or tapping a recipient pill edits it; a right click or long press opens the same menu without New message (decided 2026-10-27).
- Add to contacts…: saves the name and address to an address book, asking which ("Add to which address book?") when more than one can be written to, then opens the new contact in GNOME Contacts for editing. If Contacts cannot show it, a notice says which book it was added to.
- Show in Contacts: GNOME Contacts cannot open a pre-filled new contact (its command line only shows existing ones, and it does not open `.vcf` files), so contacts are opened through its search provider (`org.gnome.Contacts.SearchProvider`): search by address, prefer the result whose description is that address, activate it. A new contact can take a moment to reach Contacts' search, so it is retried for up to 5 s.

### Crypto

Decided 2026-10-24:

- Built 2026-10-24 on Camel's GnuPG context (gpg and the user's gpg-agent, so passphrases come from its pinentry). The composer's protection menu (None, Sign Only, Sign & Encrypt; no unsigned encryption) sits left of Send and shows the state ("Not signed", "Signed", "Encrypted"), its label giving way first when space is short. It is hidden for an account without a signing key, since encrypting to oneself needs it. Encryption uses each recipient's newest key in the keyring, so a replacing key wins.
- Signing: each account's Signing Key row lists only secret keys, with None. With a key chosen, messages are signed by default; a Sign toggle in the composer overrides it per message.
- Encryption, two switches per account: "Encrypt new messages automatically" (off by default; new messages and forwards start at Sign & Encrypt, and so do replies to unencrypted messages) and "Encrypt replies to encrypted messages" (on by default), hidden while the first is on, since replies are then encrypted anyway. Settings saved with the former Always / On Reply / Never choice are read into the two switches. The protection menu overrides it per message; a draft keeps its saved choice.
- Nothing about keys is shown while composing. On Send, when the message is to be encrypted and any recipient lacks a usable key, a dialog lists every recipient as "Key found" or "No usable key" (Camel's key listing does not tell missing keys from expired or revoked ones), with Look Up Missing Keys and Return to Message, and a full-width Send that unlocks once every recipient has a key. There is no Send Without Encryption.
- Mail encrypted to others is also encrypted to the sender's own key, so Sent and Drafts stay readable. Drafts of a message with Encrypt on are saved encrypted to the sender's key.
- Replies to encrypted mail start with Sign and Encrypt on.
- Keys come from the local keyring. A missing key is looked up only from the Send dialog's Look Up Missing Keys: by WKD (asks only the recipient's own mail domain), then a configurable keyserver, keys.openpgp.org by default. A found key's fingerprint is shown and the user confirms before it is imported into the GnuPG keyring.
- Encryption uses any key in the keyring matching the address (GnuPG's always-trust), as Thunderbird does with accepted keys; the viewer still shows when a signature comes from a key the user has not certified.
- "Encrypt replies to encrypted messages" is on by default.
- Inline (non-MIME) PGP is decrypted and verified when read, never sent.
- Autocrypt and attached keys (`application/pgp-keys`) are treated alike on receipt. A key is considered only from a trusted message: signed by a key already in the keyring for the sender's address, or passing DMARC in the provider's `Authentication-Results`. "Import keys from messages" (General): Always, Prompt (default), Never. Prompt shows a banner ("This message includes Name's encryption key. Import / Ignore"). A key different from the one already held for the address always prompts ("…a new encryption key for Name. Replace / Ignore"), even with Always. Imported keys go into the GnuPG keyring.
- Sending, per account: "Include public key in messages" (subtitle "via Autocrypt", switch; on by default when a signing key is chosen) with a child row shown only while it is on, "Also include as an attachment" (subtitle "Supports older clients", title and subtitle indented): Always, When Signed (Sign Only or Sign & Encrypt), Never.
- With Autocrypt on, every message carries the header; there is no per-message override. When the attachment setting applies, `OpenPGP_<address>.asc` appears in the composer as an ordinary attachment tile; removing it is the override. With When Signed it follows the protection menu until the user removes it. It is saved in drafts like any attachment, and goes inside the encryption when the message is encrypted.
- Viewer: a quiet line for a good signature from a known key ("Signed by Name, key ABCD…"), a warning for an unknown key, an error banner for a bad signature, a lock line for encrypted mail.

- Sign, encrypt, verify and decrypt with Camel's GPG cipher context, which drives the user's `gpg` and `gpg-agent`; passphrases go through `pinentry-gnome3`.
- Key choice per account from a gpgme list of secret keys; `gpgme_check_version()` is called once at startup.
- No key found shows an explanation, not an empty dropdown.

### Background and notifications

- The main menu ends with Quit (Ctrl+Q), which also ends background running.
- Single process. "Run in background" (General page, off by default) keeps Salutations running when the window is closed: the window is hidden and its message view cleared, and syncing, push and notifications continue. All Camel-facing code lives in the GTK-free salutations-core crate, so destroying the window (ending WebKit's web processes) or a separate daemon remains possible if idle memory matters.
- "Start at login" (off by default, needs Run in background) starts Salutations with `--background`, without a window: an autostart desktop file outside a sandbox, the Background portal's `RequestBackground` with autostart inside Flatpak.
- New-mail notifications for each account's Inbox (other folders later). One notification per new unread message: the sender's avatar as the icon, the sender as the title, the subject and a preview line as the body; clicking opens the message; buttons Delete and Junk (Junk only when the account has a Junk folder; Reply once compose exists). Neither action shows an undo notification; both are on the window's undo list.
- "Concurrent notifications" (General > Notifications): None, 4 (default), 8, 12, All, Custom ("Maximum number" row). When an account's individual notifications would exceed it, they are withdrawn and replaced by one "N new messages in Account" listing senders, with an Open Inbox button; None always shows the combined one, All never does. It is a per-device setting, so a phone can show fewer than a desktop.
- A notification is withdrawn when its message is read, moved or deleted, here or on another device (seen through push or the next check).
- No notification for mail arriving in a folder shown in the focused window.
- Each account has a "Receive server push messages" switch (IMAPX `use-idle`, which covers IDLE and NOTIFY; applies by reconnecting). It is greyed out with "Not supported by the server" when the server's capability list, asked before login on a connection of Salutations' own, has neither IDLE nor NOTIFY.
- Accounts page order: the Online Accounts note and button first, then per account: Check for new mail, Receive server push messages, Notification Sound, Download from, Download messages in (All Folders / Specific Folders), Folders (a checklist; Inbox checked, greyed out, "Required").
- Each account has a Notification Sound switch (the system's default sound). There is no notification on/off switch; GNOME Settings has one per app. Per-account sounds are not planned.
- New mail is an INBOX UID above the highest one seen before (kept between runs), unread, and not moved there by Salutations itself; the first run ever starts from what is there.
- The total unread count of the accounts' Inboxes is sent as a launcher badge (Unity LauncherEntry API): an `Update` signal after every change and every sync, and a `Query` method that docks starting or restarting later call. An account whose Inbox is unavailable (not yet opened, or reconnecting) counts with its last known number.
- Notifications use `org.freedesktop.Notifications` for its per-notification sound and image hints.

### Starting from outside, default mail app, import

- Command line, handed to the running instance when there is one: `--background` (autostart), `--compose` (a new message), a `mailto:` URI, and file paths (`.eml` files to import). The desktop file has `Exec=salutations %U`, `MimeType=x-scheme-handler/mailto;message/rfc822;`, and a "New message" desktop action (`--compose`).
- `mailto:` (RFC 6068): To (the address part and `to=`), Cc, Bcc, Subject, Body (CRLF becomes a line break) and In-Reply-To (also used as References). Every other field, including the non-standard `attach`, is ignored. A message started from outside (link, `--compose`, desktop action) shows the window and opens the composer from the default account; a message already in the composer is saved to Drafts first.
- Default account (Preferences → Accounts, shown with two or more accounts): "Used for email links and new messages started outside Salutations". Missing or unset means the first account. New message in the window keeps using the open folder's account.
- From in the composer lists every account's address and aliases; with several accounts, each entry shows its account's name under the address in the list. Choosing another account's address moves the message to that account: its name in the composer's subtitle, its signature in place of the old while the signature is on, its key and protection menu (the choice is kept when the account can sign; the old key tile goes), and a draft already saved is saved to the new account's Drafts, then deleted from the old.
- Default mail app (decided 2026-10-27): no check. A Flatpak cannot tell which app the desktop uses for `mailto:` (the user's mimeapps.list names apps that may be installed natively or as Flatpaks, and GNOME skips uninstalled ones); Geary, Stamp and Convey do not check, and Evolution's check only sees its own sandbox. On the first run only, a dialog "Default mail app": "If you haven't already done so, Salutations can be set as your default mail app in Settings." with Open Settings (Settings → Apps) and Continue. No preference, no extra permissions.
- Import (`.eml`, `message/rfc822`): "Import messages…" in the main menu (several files), opening files with Salutations from Files, or dropping files on a folder in the folder pane or on the message list. Every way shows the "Import to" dialog: the file name or count, the folder tree, Cancel and Import; a drop starts with its folder (or the open folder) chosen, so the user can still change or cancel. A click chooses a folder; Import, a double click or Enter imports. Messages are appended marked read; one whose Message-ID is already in the folder is skipped. A toast reports what was imported, already there or failed ("not an email message" when the file has no From, Date or Message-ID).
- Maybe later: opening an `.eml` as a temporary "Local messages" account (one folder, the message shown, movable into a real account, gone on quit or when emptied).

### Packaging

- Flatpak on the GNOME 51 runtime (`build-aux/net.dunevent.Salutations.json`; moved from 50 on 2026-11-07, keeping EDS 3.60.2 so the runtime and an EDS 3.62 move are tested separately; libspelling 0.4.11), bundling libical, the GOA client library and evolution-data-server 3.60.2 (Camel in-process; the source registry is the host's, over D-Bus). Crates are vendored through `cargo-sources.json`; the build is offline.
- Store listing and About (decided 2026-11-06): `salutations/data/net.dunevent.Salutations.metainfo.xml`, installed to `/app/share/metainfo` and bundled in the GResource, where the About dialog reads it (`AdwAboutDialog::from_appdata`), so name, developer, links and release notes are edited in one place. A test fails when the metainfo lacks a release for the Cargo version, whose notes the dialog shows.
  - Summary "Lean mail for GNOME Online Accounts". GOA is named because it is the requirement: GNOME Shell, Phosh, Cinnamon (and MATE and Xfce on Linux Mint, through `gnome-online-accounts-gtk`) and Budgie have a way to add GOA accounts; Pantheon's Online Accounts writes EDS sources without GOA, and KDE uses KAccounts. A slogan ("Your inbox, solved") was considered and dropped everywhere.
  - Description: GOA accounts with nothing else to set up; made for phones as much as desktops (adaptive layout, touch gestures); "Private and secure": remote content blocked until allowed then loaded without cookies, optional basic tracking removal, link checks, forged senders flagged and verified logos, OpenPGP with the user's GnuPG keys. Offline use, speed and notifications are left out as expectations rather than features.
  - Developer "Salutations contributors", id `net.dunevent`; copyright "© 2026 Salutations contributors"; project licence GPL-3.0-or-later, metadata CC0-1.0; update contact aj@dunevent.net.
  - URLs: homepage and VCS https://dev.dunevent.net/aj/Salutations, issues `/issues`, donation https://dunevent.net/donate (an About link "Donate").
  - OARS: `social-chat` intense (unmoderated mail to and from anyone). Requires a display of at least 360 px; supports pointing, keyboard and touch.
  - Branding from the icon's palette: #83b6ec light, #245b9e dark, both blue so the green envelope stands out.
  - Screenshots in `screenshots/` (excluded from the Flatpak build), referenced by their `raw/branch/main` URLs: `desktop.png` (the cabin thread open) and `mobile.png` (the expanded thread and the message, two phone windows). Each window is split on a diagonal, light left and dark right, with rounded corners and a shadow, at scale 2. They are made from dummy mail for "Jordan Lee" on the test server, with the avatar cache seeded so they show online avatars (a Libravatar portrait, a Gravatar photo) and BIMI logos of invented brands (2026-11-07); every name, logo and picture in them is made up.
  - About acknowledgements: "Built on" EDS and Camel, GOA; "X-Face decoding" FFmpeg, James Ashton for compface; "Icons" Adwaita icon theme; "Lessons learned from" Stamp, Convey. Legal sections: the Camel and EDataServer bindings (LGPL-2.1-or-later), the X-Face decoder (LGPL-2.1-or-later, © 1990 James Ashton, © 2012 Stefano Sabatini), the Adwaita icons (CC-BY-SA 3.0 or LGPL-3.0, © GNOME Project). Credits list "AJ Dunevent" under Developers (2026-11-07). AI credit goes in the README later.
  - Releases: 0.1.0 on 2026-11-07; 0.1.1 the same day with the new icon and the developer credit; 0.1.2 with GNOME 51 and a first fix for the previous message flashing; 0.1.3 the same day with the fix that works (drawn while hidden); 0.2.0 on 2026-11-16 with embedded images and rules.
  - App icon (2026-11-07): three envelopes from `scripts/draw-app-icon.py`, green in front, then blue, then purple, each 6 px further left than the one in front (`SHIFT`), so the stack fans down to the left while staying centred. It replaced a straight stack.
- Documentation (decided 2026-11-07): `README.md` is for potential users (the pitch, both screenshots, features, the AJHub install button, feedback, donations, licence in brief; no list of desktops, since GOA is the requirement and which desktops offer it can change); everything for developers (layout, licensing details, building, Flatpak, regenerating bindings, Camel findings) is in `DEVELOPMENT.md`, linked from the README.
- Permissions: network, Wayland/X11, DRI; talk to the EDS source registry (`org.gnome.evolution.dataserver.Sources5`), `org.gnome.OnlineAccounts`, `org.freedesktop.secrets`, `org.freedesktop.Notifications`, `org.gnome.Settings` (Online Accounts and Apps panels), `com.canonical.Unity`; logind on the system bus for wake-up.

## User interface

The layout, rows and headerbars follow Stamp's. Mockups: the "Salutations mockups" design canvas.

### Layout

- Desktop: three columns, with a collapsible folder pane, the message list and the message view. A two-column desktop mode (list above message) is deferred to after v1.
- The message list's width is set by dragging the message view's left edge (260 sp minimum, at most 60% of the space beside the folder pane) and is remembered across launches.
- The message view follows the system accent colour and light or dark style as they change.
- Below 900 sp the folder pane slides over the message list from the folder-pane toggle (`AdwOverlaySplitView`) and closes when a folder is clicked; arrow keys move through folders without closing it. While it slides over, its own header bar has a "Hide folders" toggle at the left (the list header's icon); the main menu stays at the right.
- Phone, below 600 sp: the message list is the first page and the message view a second page with a back button (`AdwNavigationSplitView`, usable at 360 px wide). The folder pane has no page of its own.
- The main menu's first entry is "Online Accounts…", which opens the Online Accounts panel of GNOME Settings.
- The window's close button sits on the rightmost headerbar.

### Folder pane

- The pane's header bar shows "Salutations".
- Accounts are listed in the order set with the up and down buttons beside each account's name in Preferences → Accounts; accounts not yet placed follow by name. The Accounts page ends with a note that accounts and their Mail setting are managed in Online Accounts, and an "Open Online Accounts" button. Salutations has no switch of its own for showing an account; GOA's Mail switch decides.

- One section per account: a bold account name with an expander chevron, and a flat sync button at the right of the same row.
- Sync button states: idle shows refresh and syncs now; syncing shows a spinner and cancels; offline shows a disconnected icon and retries; error shows a warning and opens a popover with the error and Retry, plus "Open Online Accounts" for sign-in errors.
- Folders: icon and name, with an expander chevron on folders that have subfolders. Each level, accounts included, has its own chevron column one step further in, and folders without subfolders keep the empty slot so icons line up. Inbox, Sent, Drafts, Trash, Junk and Archive get their own icons from the server's folder types; others get a plain folder icon.
- Top-level order: Inbox, Drafts, Sent, Junk, Trash, Archive, then the rest alphabetically. A server folder named "Outbox", left by another client, is an ordinary folder. Subfolders keep the server's order.
- v1 shows every folder. Every folder whose server reports an unread count shows it right-aligned; a count of 0 or an unknown count shows nothing. If a setting to hide counts is ever added, it applies to all folders at once, never per folder.
- Hiding, reordering and renaming folders come after v1.

### Message list

- Headerbar: folder-pane toggle and search at the left; the folder name (bold) over the account name (smaller, dimmed) in the center; sort and filter, and the selection-mode toggle, at the right.
- Rows, left-aligned | right-aligned:
  - sender avatar | (spans the row)
  - sender, bold when unread | date, smaller
  - subject, smaller, bold and accent-colored when unread | thread count badge when more than one
  - one-line preview with an ellipsis, normal text when unread and dimmed when read | star or flag, attachment and similar icons. Previews are plain text: markup, style sheets (including style rules left at the start of a server preview), comments and entities from HTML-only messages or server previews are removed
- Density matches Stamp's.
- Avatars (decided 2026-10-27): a sender in the address books shows their contact photo in the message list, the message view and new-mail notifications; without a photo, initials on a coloured circle (`AdwAvatar`), taken from the contact's name when the address book has the sender, else from the message. Addresses match ignoring case. An index of every contact with an address is loaded at startup and kept current by live views of the books (`EBookClientView`), so a photo or name changed in GNOME Contacts shows within moments; it also answers the contact menu's Add/Show at once. Photos are fetched only when an avatar needs one, decoded with GTK's own loader (gdk-pixbuf's were missing in the test sandbox), cropped square and scaled to 96 px once; vCard 4 `data:` photos and file URIs are both read. Gravatar and BIMI come later, as opt-in settings.
- Dates: time for today in the user's 12- or 24-hour clock (GNOME's `clock-format`, read through the settings portal, followed live), "Yesterday", the weekday within a week, then the date. The message view's date uses the same clock.
- Text sizes as in Stamp: sender and subject at body size, preview and date in libadwaita's caption style.
- Threads: a summary row stands for the whole thread. It looks like a message row: the participant avatar stack, "Newest Sender and X other(s)", the newest message's date, subject and preview, and the count badge, bold when any message in the thread is unread.
- Expanded, a thread lists all its messages one indent level under the summary row, each with its own slightly smaller avatar, in the same sort order as the message list. Indenting by reply depth is preferred and may return after v1.
- Phone layout: tapping a summary row only expands the thread; tapping a message opens it. Keyboard navigation highlights rows and Enter opens one. Going back to the list clears the selection and stops the R4 timer. No message is loaded out of sight.
- Reading mode: tapping a summary row expands the thread and selects its newest message (the top child when the list is newest first, the bottom one when oldest first), which starts the R4 timer. Tapping the summary row again does nothing. Any message inside can then be selected. The thread collapses as soon as the selection moves to a message outside it.
- When a thread above the selection collapses, the selected row keeps its position on screen whenever there is enough list above it to allow that.
- Thread avatars: the most recent participants stacked, newest on top with full initials, the rest showing only their edges. Up to four participants stack solid; from five on, the four most recent show, with every layer below the top one fading. The user is never counted as a participant.

### Selection mode

- Entered with the selection toggle, Space, Ctrl-click or Shift-click; rows show checkboxes.
- The header bar stays (sidebar toggle, search, sort); the selection toggle stays an icon toggle, pressed while selection mode is on. A selection toolbar slides out under the header bar, under the search bar when it is open: the message actions at the left (as in the message view), "N selected" in the center as a menu with Select All and Select None, and Read/Unread and Star at the right.
- Checked messages from several folders (search results) show every action; an action is enabled only when it fits every checked message, and its tooltip says why when it does not: Move always; Trash when none is in Trash; Delete permanently when all are in Trash or Junk; Restore when all are in Trash; Archive when none is in Trash or Archive; Mark as Junk when none is in Junk; Not Junk when all are in Junk.
- "N selected" counts individual messages, not rows. With an active search, checking acts on the results, which may span folders and accounts; each action runs per folder.
- Search with a selection: once a message is checked, a search bar without a query closes and the search button is disabled; with an active search, the query and scope are disabled too. They come back when nothing is checked (unchecking, an action, Select None, or leaving selection mode). Choosing another folder leaves selection mode. Sort and grouping stay usable. Matching new mail arrives unchecked; checked results removed elsewhere drop out of the selection.
- Thread summary rows in selection mode: tapping the row cycles expand, select all, deselect all, then select all again. A collapsed thread that is tapped again starts the cycle over from expand. Tapping the summary row's checkbox itself expands the thread and checks all its messages, or unchecks them all if every one was already checked. The checkbox shows checked, mixed or empty to match. Expanded threads collapse when a message outside them is toggled.
- The Mark Read/Unread toggle marks everything read if any selected message is unread, otherwise everything unread.
- In selection mode the message view shows "N messages selected" ("No message selected" for none) under the same envelope icon as "No message selected" in reading, instead of a message, so nothing is loaded or marked read.
- Selection mode is left with its toggle or Escape; Escape leaves selection mode before it closes search.
- In selection mode the list's cursor is shown by the focus ring only, and ↑/↓ move it into and out of threads as in reading mode without opening anything.

### Moving

- Move opens a folder picker listing every account's folders as a tree under each account's name (no headings with one account), without the current folder. No search or recent-folders list.
- Moves between accounts are allowed. Camel downloads each message and appends it to the other account, then deletes the original; flags travel, both servers must be reachable, and undo moves the messages back the same way. A toast says "Moving N messages to <account>…" while it runs.
- Rows show a star only on starred messages; the message view's star button toggles it.

- Drag and drop: message rows, thread summaries (the whole thread) and, in selection mode, a checked row (all checked messages) can be dragged onto any other folder in the folder pane, in any account; only the messages' own folder is refused. A collapsed folder or account expands after the drag rests on it for 0.7 s. Dropping is the same move as the picker, with its undo and thread confirmation. The drag shows the subject, or "N messages". Mouse and touchpad only; on touch, long press selects.

### Archive

- Archive is always offered. On an account with no Archive folder it asks: "No Archive folder is set for this account. Create one, or choose an existing folder for archived mail?" with Cancel, Choose Folder… and Create "Archive" (default). Choose Folder… uses the move picker without Inbox, Trash, Junk and Drafts. The choice is saved per account in Salutations (servers rarely let clients mark a folder as Archive) and the archive then goes ahead.

### Replied and forwarded (decided 2026-10-27)

- A sent reply flags its original Answered (`\Answered`); a sent forward adds the `$Forwarded` keyword, as Thunderbird and Apple Mail do. Both happen when Send commits the message, also when it waits in Drafts to go out later. A draft reopened later finds its original when sent (or queued) by Message-ID: a forward's X-Forwarded-Message-Id, else a reply's In-Reply-To, searched in INBOX, then Archive, then the account's other folders except Drafts, Sent, Junk and Trash.
- Forwards carry `X-Forwarded-Message-Id: <original>` (Thunderbird's header), kept in drafts.
- Message list rows show a replied icon (mail-replied-symbolic) and a forwarded icon (mail-forward-symbolic) beside the star; a thread's summary row shows them when any of its messages has them.
- Under the message's headers, above banners and attachments: "You replied to this message on <date>" and "You forwarded this message on <date>", both when both apply. The date is that of the newest message in the account's Sent whose In-Reply-To (replies) or X-Forwarded-Message-Id (forwards) names the message, found by a server search after refreshing Sent; "You last replied …" when there are several. Without a match (sent by a client that does not mark forwards, or Sent unavailable) the line has no date.

### Mark as read on reply or forward

- "Mark messages as read" gains "On reply or forward" (between Custom and Never): opening a message leaves it unread; sending a reply to it or a forward of it marks it read (at the same moment as the flags above). The read button works as always. Settings key `[read] on-response`.

### One pane at a time

- When the list and the message are separate pages (collapsed), an empty message page (the shown message was deleted here or elsewhere, or the list let go of it) goes back to the list. AdwNavigationSplitView has no such rule of its own; Salutations checks after each change of page or of the message pane.
- Only one link dialog ("Open link?" or "Link doesn't go where it says") is open at a time; clicks on links while one is open do nothing.

### Pull to refresh

- Touch only (decided 2026-10-26): pulling the message list or the search results down while scrolled to the top reveals a refresh icon over the list, highlighted once the pull is far enough (96 px); letting go there shows a spinner until the refresh ends. Mouse, touchpad and keyboard users have the account's refresh button and F5.
- On the folder list it refreshes the open folder only. An account that is not connected (offline or in error), or whose folder refresh fails or takes over 45 s, gets a full sync with the connection dropped first, so a pull never waits on a dead connection. On search results it runs the search again.
- Not in selection mode, where the list must not change.
- The list's own touch scrolling claims a touch once it moves past GTK's drag threshold, which cancelled the first version's pull on the phone. A touch that first moves down from the top (4 px) is claimed for the pull; one that first moves up or sideways is left to scrolling.

### No row context menu (decided 2026-10-25)

- Message rows have no context menu; every action is in the selection toolbar. A right click, a long press on touch, or the Menu key or Shift+F10 on the current message enters selection mode with that row checked (a thread's summary row checks the whole thread), or checks it when already in selection mode; on a checked row it unchecks that row (decided 2026-10-27). Selection mode entered this way ends when nothing is left checked, whether by unchecking or because an action (Delete, Archive, Move, Junk) took the checked messages away; Read and Star keep the selection, so they never end it. Selection mode entered with the selection button stays open with nothing checked. In selection mode a tap acts when the finger lifts, so a long press is never also a tap.
- The keyboard shortcuts window lists "Select the current message" (Menu / Shift+F10), since those keys open a menu in most apps.
- Waiting messages lost Send Now and Cancel Sending with the menu: Send commits a message, and they go out after the account's next successful sync.

### Message view

- Header bar: at the left the actions that take the message out of view, in rising severity (2026-11-07): Restore, Move, Archive, Not Junk or Junk, then Trash or Delete permanently; ordinarily Move, Archive, Mark as Junk and Trash; in Trash, Restore, Move, Mark as Junk and Delete permanently (a red trash can marked ×); in Junk, Move, Archive, Not Junk and a trash-can menu with Trash and Delete permanently. The selection toolbar uses the same order.
- Switching messages (2026-11-07): the web view keeps its last frame until WebKit draws the new page, which showed the previous message's body under the new headers for a frame or two. A new message's body is hidden until 150 ms after WebKit commits the new page, or until the load fails; Finished does not reveal it, since for load_html it follows Committed at once. A counter bumped on every load keeps a pending reveal from showing a later load early. Hidden means opacity 1/255, not 0: GTK skips drawing a widget at 0, and WebKit then holds back the new page's frames until the reveal, so the old page showed whatever the delay. Reloads of the same message stay visible. As space runs short they go into a ⋮ menu from the right. At the right Read/Unread and Star (icons and tooltips follow the message). Hidden with no message open and in selection mode.
- Restore moves a message back to the folder Salutations moved it to Trash from, recorded by summary message ID in `trash-origins` under the data directory (the last 5,000); messages trashed elsewhere go to Inbox.
- Junk: Mark as Junk sets Camel's junk flag (the `Junk` keyword) and `$Junk`, clears `NotJunk` and `$NotJunk`, and moves the message to the account's Junk folder; in Trash it only sets the flags. Not Junk does the reverse and moves the message to Inbox. Servers learn from both moves and keywords; Salutations does no local classification.
- Menus and tooltips say "Trash" for the move to Trash and "Delete permanently" for deleting; Delete permanently always asks.
- Header block: subject, then sender avatar, From, To and Date always, and Cc when present. Attachments follow as tiles like the composer's: every attachment at any depth, leaving out body text, signature and encryption control parts and images the HTML shows through `cid:`; a forwarded message is listed as `.eml`. Tapping a tile opens it with the default app (written first to `~/.cache/salutations/opened`, emptied at startup); its ⋮ menu has Open and Save As…, and Save All… (to a folder, never overwriting) appears when there are several. A message marked high importance (`Importance: high`, or `X-Priority` 1 or 2) shows a red "!" at the right, across from the date.
- The message view's header bar ends with a ⋮ menu: Print… (Ctrl+P) and Save as file… (Ctrl+S). Print uses the GTK print dialog, whose Print to File makes a PDF named after the subject; the printed page starts with the subject, From, To, Cc, Date and attachment names, a block present in every message page but shown only in print. Theme-following messages print black on white whatever the theme. The printer and options of the last print are reused within a session. Save as file writes the message as received to `<subject>.eml`, leaving out the `X-Evolution-*` headers Camel adds, which name the local account.
- Narrowing the window to one pane keeps an open message or the composer in view.
- Banners wrap their text over as many lines as they need, their buttons kept at the right.
- Remote content banner: "This message contains remote content" with a Show menu: "For this message", "Always for this sender", "Always for domain.tld". "For this message" is kept by Message-ID in a local list of the 5,000 most recently used, so it survives reselection, restarts and moves; nothing is written to the server.
- Once allowed, the banner reads "Remote content is allowed for this message" with a Remove menu: "For this message", "For sender@address", "For domain.tld". Only the rule in force is active, the broadest first: the domain when it is listed, else the address, else the message, since removing a narrower rule would change nothing.
- Preferences > General > Reading > Remote Content Allowed For lists the allowed senders and domains (one list for all accounts), each with a remove button, and Remove All, which asks first and also forgets the messages allowed one at a time.
- Remote content covers images, stylesheets, fonts, video, audio and frames. All of it is blocked until allowed; frames stay blocked even then. `<link>` resource hints (`dns-prefetch`, `preconnect`, `prefetch`, `preload`, `prerender`, `modulepreload`) are removed from every message, since the Content-Security-Policy cannot block DNS prefetch.
- Allowed remote content (images, stylesheets, fonts) is fetched by Salutations itself, without cookies, into a 50 MB least-recently-used cache in `~/.cache/salutations/remote`; the web view loads it from that cache and never reaches the network (built for stylesheets and fonts 2026-11-05; the Content-Security-Policy allows only the remote scheme, `cid:` and `data:`). Stylesheet links, `@import` and CSS `url()` in the message are rewritten like image sources; a fetched stylesheet's own addresses (fonts, background images, nested imports; relative ones resolved against the stylesheet) are rewritten when served, so images named only in a remote stylesheet now load. Accepted: `image/*`, `text/css`, `font/*` and the older font types, and `application/octet-stream` for font file names; over 10 MB (2 MB for a stylesheet) is not loaded. Reopening a message makes no request and works offline. Video, audio and frames stay blocked.
- Tracking removal (decided 2026-10-30, built 2026-11-05): Preferences → Reading → "Remove some basic tracking from remote content" ("Removes known tracking codes and your address from the addresses of remote content. Some content may not load."), off by default; nothing changes while it is off. With it on, allowed remote content is fetched without the link dialog's known tracking parameters and without parameters carrying the address of the account the message arrived in (plain, percent-encoded, base64 or URL-safe base64, MD5, SHA-1 or SHA-256 of the lowercased address, or a value equal to its local part). Only query parameters are checked. When a load fails after removal, the remote-content banner offers the next step, for that message only (kept by Message-ID in `loosened-messages` in the data directory): after a failure with tracking parameters removed, "Removed tracking stopped some content from loading" with "Allow tracking codes" (the address is still removed); after a failure with only the address removed, "Some content only loads if the sender can see your address" with "Load anyway" (nothing removed). Content that loaded is not fetched again. Compact headers hide the remote-content banner, except while it makes one of these offers (2026-11-05). Links are unchanged: they keep the link dialog's own tracking removal, and parameters carrying the address are never removed from links, since unsubscribe and confirmation links need them.

### Later

Priorities as of 2026-10-27 (the compact header, adding contacts and address-book avatars are done; the two-column layout since 2026-10-28 as Message position, embedded images since 2026-11-16): notifications for folders other than Inbox. Gravatar and BIMI avatars come after address-book photos, as opt-in. After v1: the WYSIWYG editor; reply-depth indentation is wanted but not a priority.

- Closed 2026-10-27: the unread badge and automatic reconnecting both work in use.
- Untrusted certificates (decided and built 2026-10-30), for Proton Mail Bridge's self-signed certificate on 127.0.0.1: Salutations is exactly as strict as GNOME Online Accounts. GOA validates the IMAP and SMTP certificates when the account is added and offers "Ignore" when one fails, recording ImapAcceptSslErrors and SmtpAcceptSslErrors on the account (D-Bus: org.gnome.OnlineAccounts.Mail). When Camel meets a certificate that fails validation it asks the session, which reads that account's flag for the server type and accepts only if it is set; Salutations never asks the user. Revoked certificates are always refused (Camel). Camel keeps every answer in its certificate database, so refusals are returned as "unknown" (asked again next connection) and acceptances as "temporary", and the database is emptied at each start, so a flag changed in GOA takes effect. GOA's own account check (every 5 minutes, and before EDS hands out a password) logs in to both IMAP and SMTP, so with one flag on and the other off it fails on the other server's certificate and EDS gives no password for either ("Failed to get password from GOA: The signing certificate authority is not known."); seen 2026-11-06 with Bridge, ImapAcceptSslErrors true and SmtpAcceptSslErrors false. Since then (built 2026-11-06), when EDS's lookup fails with GOA's certificate error (goa-error-quark 5, org.gnome.OnlineAccounts.Error.SSL) and the service's own flag is on, Salutations asks GOA's PasswordBased interface for that service's password directly; with the flag off the error stands. A send refused for its certificate says "The outgoing server's certificate is not trusted, and Online Accounts is not set to ignore that for this account". The flag can only be changed in `~/.config/goa-1.0/accounts.conf`, with goa-daemon stopped. Setting SmtpAcceptSslErrors=true there fixed the user's Bridge account (2026-11-06).
- Confirmed by the user 2026-11-06: Libravatar, Gravatar and BIMI logos; long press on recipient pills, message rows and folder rows (Trash and Junk). Signing with the passphrase prompt from the sandbox's own agent (GNOME's system prompt) confirmed the same day; after delta 94, long press on message-view names, Quit leaving nothing running, and encrypting and decrypting were confirmed too.
- Rules (filters), discussion started 2026-11-06: local rules only, run by Salutations; server-side Sieve was considered (ManageSieve can be detected by a `_sieve._tcp` SRV record or a probe of port 4190, but many providers lack it, Proton via Bridge included, and a server allows one active script, so managing it risks disabling the user's own) and rejected. Decided 2026-11-06:
  - Per account, an ordered list in Preferences (up and down chevrons, as for accounts); each rule edited in a dialog with a name, conditions and actions; "Create rule from this message" fills in the sender or list.
  - Run on INBOX mail the rules have not seen yet (not "unread": mail read elsewhere is still filed, and mail that arrived while Salutations was closed is handled at the next sync). Saving a rule offers to apply it once to the messages already in INBOX. Running on two devices is harmless.
  - Conditions: From, To/Cc and Subject with starts with, ends with, contains, doesn't contain or is; any header; List-ID; has attachments; DMARC result; sender is in my contacts. All or any.
  - Actions, each "Don't change" by default: Mark as Read or Unread; Apply Star or Unstar; File in a folder, Archive, Junk or Trash. No copy (Salutations has none anywhere), no reply or forward. A "Stop processing more rules" option.
  - Salutations' own engine: rules stored as plain data per account; actions go through the action queue. Not undoable.
  - Notifications only for messages that are new to Salutations, unread and still in INBOX after the rules ran.
  - Built 2026-11-16. Preferences → an account's page ends with a Rules group ("Run on new mail in Inbox, in this order"): each rule's name and what it does ("Mark as read, Move to Trips"), up and down buttons, and New rule. The rule dialog: Name; Conditions with "Apply when" All conditions match / Any condition matches, each condition a kind (From, To or Cc, Subject, List-ID, Header with its name, Message, Sender) and its test (text: contains, doesn't contain, is, starts with, ends with, ignoring case; Message: has attachments, has no attachments, passed, failed or has no sender verification; Sender: is or is not in my contacts), and Add condition; Actions: Read, Star, Move to (Archive, Junk, Trash or a folder; Inbox, Drafts, Sent and the special folders themselves are not listed) and Stop processing more rules; Delete rule when editing. Save needs a name, complete conditions and an action. Saving offers "Apply to messages in Inbox?" (Not now, Apply), which runs that rule once and reports "Rule applied to N messages".
  - "Create rule…" in the message view's ⋮ menu: a rule for the message's List-Id (List-ID contains the id in its brackets, named after the list) or else its sender (From is the address, named after the sender), in the same dialog, added after the account's rules, then the same offer to apply.
  - Rules run on INBOX mail above the highest UID already considered (the notification mark, kept between runs), so mail that arrived while Salutations was closed is handled at the next sync and mail moved into INBOX by Salutations is not. Read and Star take the last matching rule's choice; the first rule that moves a message ends its run, as does a matching rule set to stop. Moves go through the action queue without undo or toast; Junk and Trash follow "Mark as read when moving to Junk" and "…deleting". A rule moving to a folder that no longer exists, or to an Archive the account lacks, leaves the message in INBOX.
  - Text conditions on addresses compare each address, name and "Name <address>". List-ID and Header conditions fetch the message for its headers; the others use the folder summary (DMARC from the stored Authentication-Results). Rules about contacts wait up to 10 s for the address books at startup.
  - Stored in `~/.config/salutations/rules.ini`, a group per rule named `<account UID>:<position>`, conditions as a list of tab-separated entries.
- Built 2026-10-30: the selection menu's "Select read", "Select unread", "Select starred" and "Select unstarred" (each replaces the selection; in search results too). Preferences → Reading → "Mark as read when deleting" and "Mark as read when moving to Junk", both on by default; Undo makes the messages that were unread unread again. Empty Trash and Empty Junk: a banner over the list in those folders ("N messages in Trash" with "Empty Trash") and the folder's right-click or long-press menu; always confirmed, permanent. Bare web addresses (http, https, www.) and email addresses in text become links, in plain-text and HTML messages alike, outside existing links and outside head, script, style, title and textarea; trailing sentence punctuation stays outside, balanced brackets inside; they go through the same link dialog and tracking removal.
- Built 2026-10-30: print and save as .eml (see the message view).
- Built 2026-10-30: queued deletes and moves (see the message list).
- Built 2026-10-30: the filter (see the message list).
- Built 2026-10-30: hover actions (see the message list). The agreed dogfooding list is done apart from what was tabled.
- Message position (built 2026-10-28): Preferences → General → Reading → "Message position": Beside the list (default) or Below the list, for wide windows; narrow windows (below 600 sp) always show one pane. Below, the list and the message sit in a vertical pane with a draggable divider (its position is kept); the list's header bar holds the window buttons and the message keeps its action bar. While composing below, the composer takes the whole height. Switching moves the existing list and message, so the shown message stays.
- Avatar sources (decided 2026-10-27, built 2026-10-28), tried in this order: (1) address book; (2) an OpenPGP photo ID on a key in the user's keyring (gpg lists the addresses with photo IDs once at startup; the JPEG is read from `gpg --export` of that address); (3) a `Face:` header (PNG), else an `X-Face:` header (48×48, one bit; decoded after FFmpeg's port of compface, built 2026-10-30), remembered on disk from the sender's mail unless that message failed verification. These are automatic and local. Then, each behind its own switch in Preferences → General → Online avatars, off by default: (4) BIMI, only on a message that passed DMARC for the sender's domain: in the message view from its headers; in the message list from `Authentication-Results`, kept in the folder summary (the third of Camel's user-header slots, after `Importance` and `X-Priority`; Camel keeps the topmost header) or, for messages fetched before that, read from the offline copy without asking the server; rows with neither show the person's avatar. Thread summary rows show a participant's logo only when every one of their messages in the thread passed for that domain (built 2026-10-30), since a forged reply from the same address can join a thread; notifications show logos too (built 2026-10-30), for a message whose stored `Authentication-Results` shows DMARC passed for the sender's domain, drawn into a 96 px image; the logo drawn as SVG with animation and external resources off; (5) Libravatar, honouring the domain's `_avatars-sec._tcp` SRV record and never following its redirect to Gravatar; (6) Gravatar. Online requests send only the SHA-256 of the trimmed, lowercased address with `s=96&d=404` (BIMI: the domain's DNS record, then the logo), with no cookies or referrer; only for avatars on screen, never while Junk is shown. Results are cached in the cache folder: found for a week, missing for a day, BIMI per domain; DNS or network errors are not cached. A notification waits at most 5 seconds for an online picture, then goes out without one; a `Face:` or `X-Face:` picture reaches notifications only once a message from that sender has been opened.
- Embedded images in Markdown messages (built 2026-11-16): an "Embed" button in the composer's toolbar (Markdown only; renamed from "Image" 2026-11-16) opens the file chooser and puts the chosen images at the cursor, each on a line of its own; images dropped on the composer ask "Embed here or attach?" (Cancel, Attach, Embed) and are embedded where they were dropped, other dropped files attach as before. In Plain text, dropped images attach without asking, and switching a message to Plain text turns its embedded images into attachments, with a notice. A file GTK cannot draw is attached instead, with a notice. Typed image paths were considered and dropped: the sandbox cannot read a path the user did not pick or drop.
  - In the editor an image is a picture in the text (a GTK child anchor) with a ⋮ button over its corner (`osd`, readable on any picture), narrowed to the editor's width; a right click or a touch long press on the picture opens the same menu at that point. The menu (one section: with a second one GTK measured it short and it scrolled): Crop… (a dialog with a box whose edges, corners or middle are dragged), Scale… (a dialog like Stretch with the proportions locked: Width and Height in pixels, starting at the size it is shown at, changing either changes the other, and the image's full size in the text; chosen 2026-11-16 over fixed widths, whose numbers meant nothing, and over percentages, which counted from the full size, so 25% could make an image that started narrowed grow), Stretch… (width and height in pixels), Rotate (a quarter turn clockwise; one direction only, decided 2026-11-16), Flip (mirrored left to right; horizontal only), Reset (the image as inserted, at its starting size, unturned), Remove. Rotate and Flip are recorded as a turn of the image, not applied to its bytes, so it is re-encoded once when sent however often it is turned; rotating turns the shown size with the picture (shown 600 × 400, it becomes 400 × 600, scaled or stretched); Crop works on the turned picture, which becomes the new source. Images wider than 600 px start at 600. JPEGs are shown upright by their EXIF orientation, which GTK's loader ignores.
  - What is sent (decided 2026-11-16): Scale and Stretch shrink the image itself to twice the size it is shown at (for high-density screens), never enlarging it; an image at its full size, or already no larger, and not turned, is sent as it was inserted, EXIF and all. Crop cuts the pixels. Re-encoded images keep their type: JPEG (quality 85, with the `jpeg-encoder` crate, over white) for JPEGs, PNG for everything else. Resizing runs off the main thread after each change; Send waits for it. Reset goes back to the inserted file. A 4000 × 3000 phone photo shown 600 wide goes out as 1200 × 1600 at about a quarter of its size. Licensing: jpeg-encoder is MIT or Apache-2.0 with IJG-licensed parts; About and DEVELOPMENT.md carry the IJG acknowledgement.
  - In the text the composer saves and sends, an image is a Markdown image token, `![name](cid:ID)`, titled with its size when set: `"W"` (proportional) or `"WxH"` (stretched). The message carries the images as `multipart/related` (`type="multipart/alternative"`) around the alternative, each part inline with its Content-ID and file name; the HTML shows them at that size, never wider than the message. The sent plain-text part says `[image: name]` in place of each token; a draft keeps the tokens, so reopening it puts the images back at their sizes. List previews name images the same way.
  - The cursor is drawn as tall as its line, which beside an image is the image's height, so it is hidden while on a line holding an image; inserting images leaves it on the line after them.
  - Not undoable: GTK's undo history records an image's place as a plain character and its insertion not at all, so inserting or deleting an image clears the undo history. libspelling follows the buffer's length through GTK's commit notifications, which an inserted image does not send, and aborted when typing past one; the spell checker is replaced after each image goes in.
  - The ⋮ button claims its own press (the text view claims every press inside it), and its menu hangs from the composer, since a popover inside the text view moved focus into it, which scrolled the editor and closed the menu.

### Keyboard

| Key | Action |
| --- | --- |
| ↑ / ↓ | Previous / next row; landing on a thread's summary row expands it and selects its newest message |
| ← / → | Jump to the top / bottom message of the current thread |
| Page Up / Page Down, Home / End | Scroll the list |
| Enter | Open message (phone layout) |
| Space | Toggle selection of the current message, entering selection mode |
| Shift+↑ / ↓, Shift-click, Ctrl-click | Extend selection |
| Ctrl+A / Shift+Ctrl+A | Select all / select none |
| Escape | Leave selection mode or close search |
| M | Toggle read |
| Delete | Delete (move to Trash) |
| Shift+Delete | Delete permanently, after confirmation |
| Ctrl+Z | Undo the last move or delete |
| Ctrl+F | Search |
| Ctrl+P / Ctrl+S | Print / save the shown message as a file |
| A | Archive |
| Ctrl+R | Reply (with compose, milestone 4) |
| F5 | Sync the current account |
| F9 | Toggle the folder pane |
| Ctrl+, / Ctrl+? / Ctrl+Q | Preferences / keyboard shortcuts / quit |

## Packaging and sandbox

Salutations ships as a Flatpak on the GNOME runtime, built with evolution-data-server's client libraries bundled at the same version as the host's EDS daemons.

| Permission | Why |
| --- | --- |
| `--share=network` | IMAP and SMTP |
| `--socket=wayland`, `--socket=fallback-x11`, `--device=dri` | Window and WebKit rendering |
| `--talk-name=org.gnome.evolution.dataserver.Sources5` | Account list from `ESourceRegistry` |
| `--talk-name=org.gnome.evolution.dataserver.AddressBook10` | Contact completion |
| `--talk-name=org.gnome.OnlineAccounts` | GOA account state and OAuth2 tokens |
| `--filesystem=~/.gnupg` | GnuPG keyring |
| `--talk-name=org.gnome.keyring.SystemPrompter` | GNOME's system prompt, which the runtime's `pinentry-gnome3` shows passphrase requests in (added 2026-11-06) |
| `--socket=pcsc` | OpenPGP smartcards such as YubiKeys, through the sandbox's `scdaemon` (added 2026-11-06, as Evolution's Flatpak has) |
| `--talk-name=com.canonical.Unity` | Launcher badge (R8) |
| `--system-talk-name=org.freedesktop.login1` | Sync after waking from sleep |
| `--talk-name=org.gnome.Contacts.SearchProvider` | Show in Contacts, and opening a newly added contact |
| `--filesystem=xdg-cache/evolution/addressbook:ro` | Contact photos: address books keep them as files and hand out file URIs. The same permission GNOME Contacts' and Geary's Flatpaks use; the local books' folder in `xdg-data` is left out (decided 2026-10-27), so a local contact's photo stored as a file shows as initials |
| `--talk-name=org.gnome.Settings` | "Online Accounts…" and the first-run default-app note open panels of GNOME Settings |

Notifications and background autostart go through portals and need no extra permission.

The EDS D-Bus interface versions (`Sources5`, `AddressBook10`) must match the host's; check them against the GNOME runtime's EDS at each runtime bump.

GnuPG (decided 2026-11-06, as Evolution's and Seahorse's Flatpaks do): the sandbox gets `~/.gnupg` but not the host's socket folder, so gpg makes its own private socket folder and starts its own `gpg-agent` (and `keyboxd` when the keyring uses it) from the GNOME runtime, with the runtime's `pinentry-gnome3`. Nothing has to run on the host; asking users to enable a service for a mail client was rejected. The earlier setup (2026-11-05: `--socket=gpg-agent` and `xdg-run/gnupg:ro`, plus pointing gpg at the host's session bus for the host agent's pinentry) used the host's agent and listed no secret keys whenever none was running, because a read-only socket folder keeps the sandbox from starting one: a saved signing key showed as "Missing key". Costs: Salutations' agent has its own passphrase cache ("Save in password manager" in the prompt keeps the passphrase in the keyring instead). gpg-agent and scdaemon detach and would outlive Salutations, keeping the sandbox running (seen 2026-11-06, about 7 MB); on shutdown inside the Flatpak Salutations runs `gpgconf --kill all`, which stops only the sandbox's own daemons. Outside the Flatpak the agent is the user's and is left alone. When gpg cannot list secret keys, the signing-key row says "Cannot list keys:" with gpg's last error line.


## Risks and open questions

The Rust bindings to Camel were the one risk that could stop the project; milestone 1 retired it. Everything else has a known fallback.

| Risk | Impact | Mitigation or fallback |
| --- | --- | --- |
| Generated `gir` bindings for `Camel-1.2` and `EDataServer-1.2` need hand fixes, and Camel's API changes between EDS releases (3.58 removed several folder calls) | Medium | Retired as a blocker in milestone 1. EDS 3.56 is the minimum, for FuriOS; the calls whose API changed in 3.58 have both forms, chosen at build time from the installed Camel; `scripts/fix-girs.py` patches the GIR files and ABI tests check every layout and constant against the installed headers |
| Evolution's send queue and mail-ops layer (`libemail-engine`) is not part of EDS | Medium | Queue unsent mail in Drafts with a local waiting-to-send mark and retry (Compose and send) |
| WYSIWYG HTML editing in a WebKit `contenteditable` is fiddly | Medium | Markdown-to-HTML compose as the v1 HTML mode; WYSIWYG after v1 |
| Vanilla GNOME Shell shows no app badges | Low | Badge only where Dash to Dock or Dash to Panel provide it; count also in the title and notifications |
| IMAPX server-side body search varies by provider | Low | Test against the servers you use; fall back to searching cached bodies |
| EDS D-Bus interface versions can change between GNOME releases | Low | Pin to the runtime and recheck at each bump |

**Decisions (2026-10-18)**

- HTML compose: Markdown converted to HTML in v1; WYSIWYG on the roadmap.
- Message list: threaded list by default, flat list as an option.
- Layout: adaptive for Phosh from v1 (`AdwNavigationSplitView`, usable at 360 px wide).
- Background: single process for v1; Camel code isolated in `salutations-core` so a daemon split stays possible.

**Decisions (2026-10-19)**

- EDS 3.56 is the minimum version, so Salutations builds on FuriOS (Debian forky, EDS 3.56.2).
- Read state: automatic mark-as-read on by default after 2 s, replacing the earlier never-automatic rule (R4).
- UI: three-column desktop in v1, following Stamp; the details are under User interface.
- Sync: "All messages" or "Specific folders" per account, with a rolling age window; Salutations writes these to EDS as the only client.
- Remote content: also allowable per sender domain (R13).
- Selection mode: Select All and Select None as visible buttons.
- Unread counts: shown on every folder that has one, with 0 hidden; no per-folder setting.
- Threads: summary rows with auto-expand and auto-collapse, one indent level in v1, a stacked participant avatar and an "and X other(s)" sender line.
- Slow Camel calls use the bindings' async (`*_future`) versions on the GTK main loop, with no hand-written worker threads.
- Plain text: interface font by default, with a monospace preference.
- Folder order: Inbox, Drafts, Sent, Junk, Trash, Archive, then the rest; no special Outbox folder.
- Links: confirmation dialog with the destination's domain in bold, an always-on warning when link text names another site, and a remembered "Remove site tracking" checkbox that previews what it removes.
- Sender verification: DMARC failures from the provider's `Authentication-Results` are flagged; passes get no badge (R16).
- Undo: actions show at once and reach the server through a queue; one merging toast and Ctrl+Z reverse them. No delayed commits.
- Unsent mail: stays in Drafts, italic and marked waiting to send, rather than in an Outbox or in Sent.
- HTML in dark mode: follows the theme only when the message declares dark support or sets no colours; white otherwise, with no setting.
- Online Accounts: first entry of the main menu, and a button in the sign-in error popover.
- Narrow layouts: the folder pane is an overlay opened from its toggle, not a page.
- Startup: cached folders and INBOX first, connection in the background; one folder listing per sync.
- Remote content: "For this message" remembered by Message-ID; banner says "remote content"; resource hints stripped; remote images to be cached by Salutations (50 MB, least recently used).
- Phone threads: a tap on a summary row only expands it.
- Offline sync settings: in Preferences → Accounts; "All time" added to the age window; default Specific Folders (INBOX) and 90 days.
- Quotes: long ones folded under a "Show quoted text" bar; short ones stay visible.
- Checking for mail: per-account presets with Custom, default 15 minutes; plus sync on network return and wake.
- Mark as read: one row of presets (Immediately, 2, 5, 10, 30 seconds, Custom, Never) replacing the checkbox and delay (R4).
- Preferences: presets with a Custom number shown only when chosen; fixed dialog height from the window's.
- Offline cleanup: bodies of folders switched off and of messages outside the window are deleted when settings change and on every sync.

## Lessons from Stamp and Convey

Salutations exists because neither existing GTK4 client meets the requirements yet; each lesson below is a bug found in their source on 2026-10-18 that Salutations must design against.

| Client | Basis | Why not use it |
| --- | --- | --- |
| [Stamp](https://gitlab.gnome.org/jbrummer/stamp) | \~30k lines of C on EDS/Camel; mail, contacts and calendar suite | Early; marks mail read immediately; deletes reappear; PGP key cannot be chosen |
| [Convey](https://gitlab.gnome.org/donnybeelo/convey) | \~130k lines of Vala; hard fork of Geary with its own IMAP engine | Marks visible mail read after 250 ms with no setting; large inherited engine |

| Bug in Stamp | Cause | Salutations rule |
| --- | --- | --- |
| Read delay setting has no effect | `mark-read-timeout` is bound in preferences but never read; `mark_visible_messages_as_read()` runs on every scroll | R4: only a cancellable timer that reads the setting marks mail read; scrolling never does |
| Deleted messages come back | Each new trash call clears the pending undo batch and cancels the in-flight transfer, so earlier batches are hidden but never moved | R14: every pending batch is kept until committed or undone; one cancellable per batch |
| PGP key list shows only "None" | `gpgme_check_version()` is never called, so `gpgme_new()` fails silently | Initialize gpgme at startup; show an error, never an empty list |
| Chosen key is ignored | The composer signs with a `NULL` signer instead of the saved key | R12: the configured key is passed to every sign and encrypt call |
| Other people's keys offered for signing | Key list includes public keys with `has_encrypt` | List only secret keys for the signer choice |
| No keys inside the Flatpak | A read-only host socket folder with no host agent running (2026-11-06) | The sandbox runs its own agent; see Packaging and sandbox |

The EDS/Camel route itself is sound: Stamp's bugs are all in its UI and glue code, not in Camel.

## Milestones

Each milestone ends in something usable; milestone 1 decided that the Camel approach holds.

1. **Binding spike.** Done 2026-10-18. Bindings for `Camel-1.2` and `EDataServer-1.2` (`EBook-1.2` moves to milestone 4); a CLI lists GOA mail accounts, opens INBOX over IMAPX and prints subjects. Passed against an IMAP account from GOA, using the password path.
2. **Read-only client.** The User interface layout: folder tree with sync status, threaded and flat message lists, selection mode, viewer with blocked remote content, link checks and sender verification, the R4 read setting, explicit mark read and unread, keyboard navigation (R1–R5, R13, R16).
3. **Message management.** Feature complete 2026-10-20, in testing; drag and drop added 2026-10-23. Move, delete with undo, archive, flags, row context menus, drag and drop to folders; deletes that stick (R14). Search in a folder, across an account and across all accounts (R9).
4. **Compose and send.** Built 2026-10-23, in testing: composer, replies, forwards, drafts, sending to Sent, the send queue, contact completion, spell check, aliases, signatures and notification Reply.
   Original scope: Plain text and Markdown-to-HTML compose, contact completion (`EBook-1.2` bindings), attachments, drafts, a send queue in Drafts with retry (R10, R11, R15).
5. **Background.** Window-less running, autostart, notifications, unread badge (R6–R8). In testing 2026-10-20.
6. **Crypto.** Built 2026-10-24, in testing. Per-account key choice; sign, encrypt, verify and decrypt (R12); key lookup, Autocrypt and attached keys.
7. **v1.** Flatpak manifest with the permissions above, app icon, Flathub submission. After v1: a WYSIWYG HTML editor, the two-column desktop layout and reply-depth indentation in threads.
