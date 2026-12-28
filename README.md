<p align="center">
  <img src="crates/salutations/data/icons/scalable/apps/net.dunevent.Salutations.svg" width="128" alt="Salutations icon">
</p>

# Salutations

**Lean mail for GNOME Online Accounts**

<p align="center">
  <img src="data/screenshots/phone-inbox.png" width="250" alt="The inbox on a phone">
  <img src="data/screenshots/phone-message.png" width="250" alt="A message on a phone">
  <img src="data/screenshots/phone-composer.png" width="250" alt="Replying in rich text on a phone">
</p>

Salutations reads and sends mail from the accounts you've added to GNOME
Online Accounts. There is nothing else to set up: switch Mail on
for an account in Settings and it shows up, folders and all.

## Made for phones as much as desktops

<p align="center">
  <img src="data/screenshots/desktop.png" width="760" alt="A conversation on the desktop, in light and dark styles">
</p>

- An adaptive layout: three panes on a wide screen, the message beside or
  below the list, and one pane at a time on a phone.
- Touch throughout: pull to refresh, long press to select, and tap a
  name for its contact menu.
- Hover actions, drag to folders, and keyboard shortcuts on the desktop.

## Private and secure

- **Remote content stays blocked** until you allow it for a message, a
  sender, or a whole domain. When it loads, Salutations fetches it
  itself, without cookies, so senders learn as little as possible.
- **Basic tracking can be removed** from remote content: known tracking
  codes and your own address are stripped before anything is fetched.
- **Links are checked before they open.** A link whose text names a
  different site is flagged, and tracking parameters and redirect
  wrappers can be removed.
- **Forged senders are flagged** when your provider's checks (DMARC)
  show a message did not come from the domain it claims. Verified
  senders can show their brand logo (BIMI).
- **Look-alike addresses are called out.** A sender whose name shows
  someone else's address, or whose domain uses letters that only look
  like familiar ones, is marked as possibly imitating another, and links
  to such sites always ask first, showing their address in
  ASCII-compatible encoding (Punycode). Addresses are also drawn so
  pairs like rn and m are easier to tell apart.
- **OpenPGP signing and encryption** use your own GnuPG keys. Missing
  keys for recipients can be looked up, and keys that trusted senders
  include are offered for import.

## Reading and organizing

- Threaded or flat lists, newest or oldest first, with filters for
  unread, starred, and messages with attachments.
- Labels on Gmail, Proton Mail, and Fastmail work as labels, not as
  folders full of copies: each message is listed once with its labels
  beside it, a label bar narrows the list to the labels you pick, and
  labels are added or removed from any message.
- Star, mark read, move, archive, Junk, and Trash, all with undo. The list
  responds at once, so clearing out a full inbox never waits on the
  server.
- Rules that mark, star, or file new mail as it arrives, by sender,
  recipients, subject, mailing list, any header, attachments, sender
  verification, or whether the sender is in your contacts. Start one from
  any message, and run it once on what is already in your inbox.
- An optional Unified Inbox that lists the Inboxes of the accounts you
  choose together, with every action going to each message's own account.
- Selection mode for working through many messages, with quick
  selection of all read, unread, starred, or unstarred messages.
- Search a folder, an account, or every account, including message
  bodies on the server. Narrow it with `from:`, `to:`, `subject:`,
  `is:`, `has:attachment`, `before:`, and `after:`.
- Unsubscribe from mailing lists right from the message: Salutations
  sends the list's own one-click request or unsubscribe email for you,
  and says when it's done.
- Full or compact message headers, folded quotes, printing, and saving
  messages as files.
- Attached photos open in a built-in viewer: swipe or use the arrow keys
  to go through every image in the message, pinch or scroll to zoom, and
  watch animated GIFs and WebPs play.
- Avatars from your address book, OpenPGP photo IDs, and the `Face:` and
  `X-Face:` headers; Libravatar and Gravatar if you turn them on.

## Writing

- Rich text, plain text, or Markdown sent as formatted mail.
- Identities for every address you send from, each with its own name,
  signature, format, and encryption key. Replies go out from the address
  the mail was sent to.
- Images right in the text, embedded with a button or by dropping them,
  then cropped, scaled, stretched, rotated, or flipped. Large photos are
  sent at the size they are shown, not at full size.
- Recipient completion from your address books, attachments by drag and
  drop, and spell checking.
- Drafts are saved to the server as you write, and mail written offline
  waits and goes out once you are back online.

## Always there

- Keeps running with the window closed, and can start at login.
- Notifications for new mail with the sender's avatar, sound switchable
  per account, and an unread count on the dock icon.
- Works with self-signed servers you have accepted in GNOME Online
  Accounts, such as [Pont](https://dev.dunevent.net/aj/Pont) and
  [Proton Mail Bridge](https://proton.me/mail/bridge).

## Installing

### Flatpak (recommended)

| <a href="https://ajdunevent.github.io/AJHub/"><picture><source media="(prefers-color-scheme: dark)" srcset="https://ajdunevent.github.io/AJHub/badges/button-dark.svg"><img src="https://ajdunevent.github.io/AJHub/badges/button-light.svg" alt="AJHub, published with FrogPak" height="48"></picture></a> | <a href="https://furihub.github.io/repo/"><picture><source media="(prefers-color-scheme: dark)" srcset="https://furihub.github.io/repo/badges/button-dark.svg"><img src="https://furihub.github.io/repo/badges/button-light.svg" alt="FuriHub, published with FrogPak" height="48"></picture></a> |
| --- | --- |
| x86_64 & aarch64 | aarch64 only |

## Permissions

| Permission | Used for |
| --- | --- |
| `--share=network` | Connecting to mail servers, key servers, and avatar services you turn on |
| `--share=ipc`, `--socket=wayland`, `--socket=fallback-x11`, `--device=dri` | Display |
| `--talk-name=org.gnome.OnlineAccounts`, `--talk-name=org.gnome.evolution.dataserver.Sources5` | Your mail accounts and their sign-ins |
| `--talk-name=org.gnome.evolution.dataserver.AddressBook10`, `--filesystem=xdg-cache/evolution/addressbook:ro` | Completing recipients, and contact photos as avatars |
| `--talk-name=org.gnome.Contacts.SearchProvider` | Showing a sender in Contacts |
| `--filesystem=~/.gnupg`, `--socket=pcsc` | Your OpenPGP keys, including smartcards such as YubiKeys |
| `--talk-name=org.gnome.keyring.SystemPrompter`, `--talk-name=org.freedesktop.secrets` | Asking for your key's passphrase, and remembering it if you choose |
| `--talk-name=org.freedesktop.Notifications` | New mail notifications, with their sound and picture |
| `--talk-name=com.canonical.Unity` | The unread count on the dock icon |
| `--talk-name=org.gnome.Settings` | Opening the Online Accounts and Apps pages in Settings |
| `--system-talk-name=org.freedesktop.login1` | Checking for mail after the device wakes |

## Feedback and support

Bugs and ideas are welcome in the
[issue tracker](https://dev.dunevent.net/aj/Salutations/issues).
If you would like to support the work,
[donations](https://dunevent.net/donate) are appreciated.
Building from source and the technical details are in
[DEVELOPMENT.md](data/DEVELOPMENT.md).

## AI Disclaimer

This project has relied extensively on AI-assisted development, primarily Anthropic's Claude (various models), under human direction and manual testing.

## License

Salutations is free software under the GNU General Public License,
version 3 or later. Some parts carry their own licenses; see
[DEVELOPMENT.md](data/DEVELOPMENT.md#licensing).
