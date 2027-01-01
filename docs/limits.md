# Limits

**English** | [Русский](limits.ru.md)

What Pwnger does not protect from, and what does not work the way people may expect.

## Security

- **No external audit.** The algorithms are the ones of CNSA 2.0, but the protocol is a hybrid of its own and holds no certificate.
- **Tor is classical.** Whoever records connections today may learn later who talked to whom, but not what was said. Tor does not protect from somebody who sees both ends of a connection.
- **Your provider sees that you use Tor.** On phones it also sees when messages move: cover traffic is off there by default to save the battery.
- **Whoever holds the unlocked device reads everything.** Hidden chats protect only from a person who opens the app and does not know their password.
- **A locked window on a computer and a locked app on a phone keep the keys in memory,** or no message could arrive. Any finger known to the computer opens the window, if that is turned on. "Log out" erases the keys.
- **An administrator can read the memory.** The main keys lie in pages that stay out of swap and dumps, and other programs of the same user are refused the memory of Pwnger on Linux and Windows. That does not stop an administrator, the system itself, a replaced program or one that reads the keyboard and the screen. Hibernation writes all memory to the disk. Open letters, the keys of conversations and a password while it is typed lie in ordinary memory.
- **The number of profiles is visible:** on a computer from the names of their files and on the entry screen, on a phone in the settings, once any profile is open. A duress password or PIN erases only the profile it was set in.
- **A stopwatch may tell a duress password from an ordinary one.** Both are checked equally long, but the new empty database then takes a moment more to open.
- **The other person can keep what they got.** View once and disappearing messages do not stop a photo of the screen or a changed program. Screenshots on your own device are blocked on Android; Windows is asked to leave the window out of them, and so is macOS, but since macOS 15.4 programs that record the screen may see it all the same; Linux has nothing of the kind. A switch in the settings allows them.
- **Flash memory may keep old copies** of what was erased, encrypted. After the duress password the key is destroyed last: a power cut in the first moments leaves the old data readable with the real password.
- **Earlier copies survive the duress password:** backups and files saved to the device.
- **A stranger's link is trust on first use** until the safety codes are compared.
- **A mailbox knows when and how much,** and how many people write to its owner. It does not know who they are or what they write.
- **A link opens in the browser, past Tor.** The site sees your IP address. For a link in a message the program asks before that and shows the whole address.

## Delivery

- If both people are never online together, neither has a mailbox, and they never exchange nearby or by a file, the message does not arrive. It waits 14 days.
- A mailbox keeps mail in memory: a restart erases it. Senders send it again when they are online, while the 14 days last.
- Over a connection slower than about 100 kbit/s the first start takes more than ten minutes.
- Files over 2 MB move only while both are online, and go on from where they stopped.
- A channel is handed out only by its owner's device.
- Views and reactions in a channel carry no names, so whoever has the link can add to them. They are not votes. Only the latest 50 posts are counted, and a reaction reaches the other readers after up to 20 minutes.
- Only the creator of a group changes its membership. If the creator is gone, it stays as it is.

## Blocking

- Where only allowed addresses are reachable, Tor needs a bridge that suits, or people nearby.
- The built-in bridges are public and are blocked first. Your own can be added.

## Without the internet

- Android 10 and 11 look for devices over Bluetooth only while the app is on the screen. Wi-Fi groups need Android 13 for work in the background.
- A long conversation through strangers' phones is slow: one message per exchange.
- Nearby devices notice that Pwnger is running here.

## Data

- A forgotten password cannot be recovered. The 24 words restore the identity. A backup file restores contacts, chats and settings, but not disappearing messages, attachments that open once, stories and attachments of drafts: the full list is in [the specification, section 14](specification.md).
- Contacts added after a backup was made are not in it.
- The file of the database shows how many chats there are, how many messages each has and roughly how large they are, but no names and no content.
- One identity must not run on two devices at once.
- The name of a received file is cut to 120 bytes, its ending stays.
- A set of stickers holds up to 30 of them. One heavier than 2 MiB moves only while both people are online. Its author can mark it: the pictures are checked for their form, not for what they show.

## Translation

- A machine translates, and it makes mistakes. The original is one press away.
- One language for a chat. In a group where people write in several, the others are translated only if they are on the device and the guess is sure. A short message may be taken for another language.
- Bold and the like inside a sentence are lost in the translation.
- Hugging Face, where the files lie, sees that somebody takes a language, and which one. Through Tor it does not see who; directly it sees the network address.
- While a message is translated, one core and about 124 MB of memory are busy: about 4 s for 1 KB on a server, longer on a phone. Messages over 2048 bytes are translated only by hand.

## Features that are missing

Calls, message editing, several devices with one identity.
