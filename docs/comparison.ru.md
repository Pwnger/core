# Сравнение

**Русский** | [English](comparison.md)

Pwnger рядом с Tox, Briar, Session, Knit, Signal и WhatsApp. Только факты из документов и кода каждого проекта, декабрь 2026 года. «Не нашли» не значит «этого нет». Источники — в конце.

Зрелости в таблицах нет: остальными пользуются годами, а Pwnger — ещё нет.

## Коротко

| | Pwnger | Tox | Briar | Session | Knit | Signal | WhatsApp |
|---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|
| Без номера телефона | ✅ | ✅ | ✅ | ✅ | ✅ | ❌ ¹ | ❌ |
| Без центральных серверов | ✅ | ✅ | ✅ | ✅ | ✅ | ❌ | ❌ |
| Сквозное шифрование по умолчанию, в группах тоже | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Постквантовый обмен ключами | ✅ | ❌ | ❌ | ❌ | ❌ ² | ✅ | 🟡 ³ |
| Украденный ключ не открывает прошлое | ✅ | ✅ | ✅ | ❌ | ✅ | ✅ | ✅ |
| Скрывает IP-адрес от собеседника | ✅ | ❌ | ✅ | ✅ ⁴ | 🟡 ⁴ | 🟡 ⁴ | 🟡 ⁴ |
| Никто не узнаёт, кто с кем переписывается | ✅ ⁵ | 🟡 | ✅ | 🟡 | ❌ | 🟡 | ❌ |
| Работает без интернета | ✅ | 🟡 ⁶ | ✅ | ❌ | ✅ | ❌ | ❌ |
| Передаёт сообщения через телефоны незнакомых людей | ✅ | ❌ | ❌ | ❌ | ✅ | ❌ | ❌ |
| Доставка, пока вас нет в сети | 🟡 ⁷ | ❌ | 🟡 ⁷ | ✅ | 🟡 | ✅ | ✅ |
| Звонки | ❌ | ✅ | ❌ | 🟡 | 🟡 ⁸ | ✅ | ✅ |
| Несколько устройств | ❌ | ❌ | ❌ | ✅ | ❌ | ✅ | ✅ |
| Открытый код | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ❌ |
| Опубликован внешний аудит | ❌ | ❌ | ✅ | ✅ | ❌ | 🟡 ⁹ | 🟡 ⁹ |

¹ Без номера — только в платной бета-версии для Android. ² Написан, но в выпусках выключен. ³ С декабря 2026 года его постепенно включают в личных чатах. ⁴ Кроме прямых звонков; сервер пересылки Knit в интернете адрес видит. ⁵ Почтовый ящик, если его завести, видит номера пишущих, но не кто они. ⁶ Только в общей локальной сети. ⁷ Сообщение ждёт у отправителя или в вашем почтовом ящике. ⁸ Голос вдвоём; группа говорит как по рации. ⁹ Проверены части: у Signal — протокол и каталог ключей, у WhatsApp — резервные копии, контакты и каталог ключей.

## Защита

| | Pwnger | Tox | Briar | Session | Knit | Signal | WhatsApp |
|---|---|---|---|---|---|---|---|
| Шифрование | своё гибридное рукопожатие и рэтчет | NaCl | свой протокол | свой протокол; открытые сообщества не шифруются | похоже на X3DH, рэтчет по эпохам | PQXDH, Triple Ratchet | протокол Signal; каналы не шифруются |
| Квантовый компьютер | рукопожатие, смена ключей, подписи; сам Tor не защищён | нет | нет | в разработке | написано, выключено | рукопожатие, смена ключей | личные чаты, включают постепенно |
| Защита возвращается после кражи ключа | да, если дальше обмен идёт без вора | нет: вор может выдать себя за других | нет | нет | ключи сеанса по эпохам | да | личные чаты |
| Проверка собеседника | код; приглашение, снятое при встрече, проверяет обоих | номер и есть ключ | QR при встрече | сравнить номер | номер и QR | код, автоматически | код, автоматически |
| Кто видит IP-адрес | первый узел Tor или мост | друзья, участники открытых групп | первый узел Tor | первый узел; при звонке собеседник | между телефонами рядом никто; сервер пересылки; при звонке собеседник | сервер; при прямом звонке собеседник | сервер; при прямом звонке собеседник |
| Кто узнаёт, кто с кем переписывается | из сообщений — никто; тот, кто видит оба конца Tor, может догадаться по времени; почтовый ящик видит номера | узлы DHT, частично | никто | узел видит номер получателя | телефоны, которые передают сообщения | сервер знает получателя, отправитель скрыт | компания |
| Против блокировок | мосты Tor, встроенные и свои | прокси, пересылка по TCP | встроенные мосты Tor | не нашли | свой сервер пересылки | маскировка под чужой домен, прокси | прокси |
| База на устройстве | всегда под паролем | пароль по желанию | всегда под паролем | ключ в системе | ключ в системе | ключ в системе | нашли мало сведений |

## Без интернета

| | Pwnger | Tox | Briar | Knit |
|---|---|---|---|---|
| Чем связывается | Bluetooth, общая сеть Wi-Fi, группы Wi-Fi Direct, файл | общая сеть | Bluetooth, Wi-Fi, карты памяти | Wi-Fi Aware, Bluetooth, по желанию LoRa |
| Через чужие телефоны | да, сколько угодно передач | нет | только участники той же группы или блога | да, до 8 передач |
| Хранит чужие сообщения | 7 дней | нет | нет | сутки |
| Что видит тот, кто передаёт | запечатанное сообщение, адрес, куда оно идёт, и метку очереди или номер пишущего | — | — | кто кому пишет |
| Отправляет через чужой интернет | да, с согласия владельца | нет | нет | через серверы пересылки |

Session, Signal и WhatsApp без интернета не работают.

## Возможности

| | Pwnger | Tox | Briar | Session | Knit | Signal | WhatsApp |
|---|---|---|---|---|---|---|---|
| Звонки | нет | голос, видео, голосовые группы | нет | вдвоём, бета | голос вдвоём, рация для групп | группы до 75 | до 32 |
| Группы | до 64 | с ролями | да, приглашает создатель | до 100 | да | до 1000 | до 1024 |
| Каналы | да | нет | блоги, форумы | открытые сообщества | комната для тех, кто рядом | нет | да |
| Вложения | голосовые, фото, видео, файлы до 256 МБ | файлы без предела, пока оба в сети | фото | до 10 МБ | до 8 МБ, напрямую до 8 ГБ | до 100 МБ | до 2 ГБ |
| Истории | да | нет | нет | нет | не нашли | да | да |
| Исчезающие сообщения | да | не нашли | 7 дней | да | не нашли | да | да |
| Правка сообщений | нет | не нашли | нет | не нашли | в работе | да | да |
| Резервная копия | 24 слова и зашифрованный файл | файл профиля | нет | фраза: личность, недавние контакты | файл и ключ | в облаке или на устройстве, зашифрована | в облаке, шифрование по желанию |
| Сколько ждёт сообщение | 14 дней у отправителя или в вашем ящике | пока оба не окажутся в сети | пока оба не окажутся в сети, либо лежит в вашем ящике | 14 дней | сутки на телефонах рядом | до 45 дней | 30 дней |
| Платформы | Android, Linux, Windows, macOS; iOS в работе | Android, 3 компьютерные | Android, на компьютере бета | телефоны, 3 компьютерные | Android, iPhone | телефоны, 3 компьютерные | телефоны, Windows, macOS, браузер |
| Лицензия | AGPL 3.0 | GPL 3.0 | GPL 3.0 | GPL 3.0 | GPL 3.0 | AGPL 3.0 | закрытая |

## Источники

- **Tox:** [c-toxcore](https://github.com/TokTok/c-toxcore/blob/master/README.md), [протокол](https://toktok.ltd/spec.html), [вопросы](https://tox.chat/faq.html), [кража ключа](https://github.com/TokTok/c-toxcore/issues/426).
- **Briar:** [как устроен](https://briarproject.org/how-it-works/), [руководство](https://briarproject.org/manual/), [режим поддержки](https://briarproject.org/news/2026-maintenance-mode/), [Mailbox](https://briarproject.org/download-briar-mailbox/), [изображения и исчезающие сообщения](https://briarproject.org/news/2021-briar-1.3-released/), аудиты [2017](https://briarproject.org/news/2017-beta-released-security-audit/) и [2023](https://opentech.fund/wp-content/uploads/2024/06/report_briar-android.pdf).
- **Session:** [вопросы](https://getsession.org/faq), [протокол v2](https://getsession.org/blog/session-protocol-v2-update), [сообщества](https://sessionapp.zendesk.com/hc/en-us/articles/4439201907225-What-are-Communities), [код узла](https://github.com/session-foundation/session-storage-server), [аудит](https://blog.quarkslab.com/audit-of-session-secure-messaging-application.html).
- **Knit:** [описание](https://github.com/getknit/knit/blob/main/README.md), [безопасность](https://github.com/getknit/knit/blob/main/SECURITY.md), [изменения](https://github.com/getknit/knit/blob/main/CHANGELOG.md), [сроки хранения](https://github.com/getknit/knit/blob/main/app/src/main/java/app/getknit/knit/data/forward/ForwardRepository.kt), [число передач](https://github.com/getknit/knit/blob/main/app/src/main/java/app/getknit/knit/mesh/protocol/Wire.kt), [iPhone](https://github.com/getknit/knit-ios).
- **Signal:** [PQXDH](https://signal.org/docs/specifications/pqxdh/), [Triple Ratchet](https://signal.org/blog/spqr/), [скрытый отправитель](https://signal.org/blog/sealed-sender/), [без номера, бета](https://www.privacyguides.org/news/2026/09/16/signal-enables-phone-number-less-registration-in-beta/), [резервные копии](https://signal.org/blog/backup-improvements/), [проверка ключей](https://signal.org/blog/automatic-key-verification/), [устройства](https://signal.org/blog/a-synchronized-start-for-linked-devices/), [группы](https://support.signal.org/hc/en-us/articles/360007319331-Group-chats), [звонки](https://signal.org/blog/call-links/).
- **WhatsApp:** [описание защиты](https://www.whatsapp.com/security/WhatsApp-Security-Whitepaper.pdf), [постквантовая защита](https://engineering.fb.com/2026/12/21/security/accelerating-metas-migration-to-post-quantum-cryptography/), [политика](https://www.whatsapp.com/legal/privacy-policy), [каналы](https://faq.whatsapp.com/290544379966533/), [звонки](https://engineering.fb.com/2023/11/08/security/whatsapp-calls-enhancing-security/), [резервные копии](https://engineering.fb.com/2021/09/10/security/whatsapp-e2ee-backups/), [файлы](https://blog.whatsapp.com/reactions-2gb-file-sharing-512-groups), [группы](https://faq.whatsapp.com/3242937609289432/), [групповые звонки](https://faq.whatsapp.com/1148204430154253), аудиты [резервных копий](https://www.nccgroup.com/research/public-report-whatsapp-end-to-end-encrypted-backups-security-assessment/) и [каталога ключей](https://www.nccgroup.com/research/public-report-whatsapp-auditable-key-directory-akd-implementation-review/).
- **Pwnger:** [спецификация](specification.ru.md), [замеры](benchmark.ru.md), [ограничения](limits.ru.md).
