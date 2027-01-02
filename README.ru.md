<div align="center">

<img src="docs/img/icon.svg" width="88" alt="">

# Pwnger Core

**Протокол, шифрование и сеть мессенджера Pwnger, на Rust.**

[![CI](https://github.com/Pwnger/core/actions/workflows/ci.yml/badge.svg)](https://github.com/Pwnger/core/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2FPwnger%2Fcore%2Fmain%2Frust-toolchain.toml&query=%24.toolchain.channel&label=rust&color=b7410e)](rust-toolchain.toml)
[![AGPL-3.0](https://img.shields.io/badge/licence-AGPL--3.0-0e5a52)](LICENSE)

**Русский** | [English](README.md)

[Архитектура](docs/architecture.ru.md) · [Спецификация](docs/specification.ru.md) · [Сравнение](docs/comparison.ru.md) · [Замеры](docs/benchmark.ru.md) · [Ограничения](docs/limits.ru.md) · [Политика приватности](PRIVACY.ru.md)

</div>

---

> [!IMPORTANT]
> Внешнего аудита безопасности не было. Не полагайтесь на Pwnger там, где из-за ошибки может пострадать человек.

## Что это

Pwnger — приватный мессенджер без своих серверов. Устройство каждого человека — служба в сети Tor, и сообщения идут прямо от одного к другому; вместо этого их может принимать почтовый ящик. Без интернета они идут по Wi-Fi и Bluetooth, через людей рядом. Личность создаётся на устройстве из 24 слов: ни номера телефона, ни почты.

В этом репозитории лежит всё, что у клиентов общее. В самих клиентах — только интерфейс.

```mermaid
flowchart LR
    A[Ваше устройство] -->|оба в сети| T((Tor)) --> B[Устройство собеседника]
    A -->|собеседника нет в сети| M[(Почтовый ящик<br/>по желанию)] --> B
    A -.->|нет интернета| N[Люди рядом<br/>Wi-Fi, Bluetooth] -.-> B
```

## Главное

- **Гибридное шифрование.** ML-KEM-1024 и ML-DSA-87 вместе с P-384, AES-256-GCM и SHA-384. Ключи обновляются по ходу переписки.
- **Только Tor.** Клиент Tor — [arti](https://gitlab.torproject.org/tpo/core/arti), он встроен. Своё состояние он на диск не пишет: в зашифрованной базе остаются только выбранные входные узлы. Для сетей с блокировкой есть готовые мосты, можно добавить и свои.
- **Ни учётных записей, ни серверов проекта.** Ни у кого нет списка, кто с кем переписывается; о чём ещё можно догадаться по времени обмена, сказано в [Ограничениях](docs/limits.ru.md). Почтовый ящик на то время, пока вас нет в сети, заводят по желанию. Он работает на вашем компьютере с Linux.
- **Работает без интернета.** Сообщения идут через чужие телефоны: прочесть их те не могут, но видят адрес, на который идёт каждое.
- **Текст, голосовые, фото, видео, файлы до 256 МБ, места на карте, истории, списки с отметками, стикеры и их наборы, группы до 64 человек, каналы с просмотрами и реакциями.**
- **Блокировка человека, в общих группах тоже.**
- **Перевод на самом устройстве.** Сообщения на 59 языках переводят модели Firefox Translations. Ничто не покидает устройство; файлы языка загружаются, когда вы об этом попросите, через Tor или напрямую, как вы выберете.
- **Просмотр один раз, исчезающие сообщения, скрытые чаты, пароль под принуждением, зашифрованная резервная копия.**

## Клиенты

| Платформа | Репозиторий | Интерфейс |
|---|---|---|
| Android 10+ | [android-client](https://github.com/Pwnger/android-client) | Kotlin, Jetpack Compose |
| Linux | [linux-client](https://github.com/Pwnger/linux-client) | Rust, GTK 4 и консоль |
| Windows 10 1809+, бета | [windows-client](https://github.com/Pwnger/windows-client) | Rust, GTK 4 |
| macOS 15+, Apple silicon, бета | [macos-client](https://github.com/Pwnger/macos-client) | Rust, GTK 4 |
| iOS, в работе | [ios-client](https://github.com/Pwnger/ios-client) | Swift |

## Сборка и тесты

Нужны Linux, rustup (он сам поставит нужный Rust), CMake, компилятор C, libclang и заголовки D-Bus.

```sh
git clone https://github.com/Pwnger/core && cd core
cargo test --workspace
```

| Каталог | Что внутри |
|---|---|
| `crates/net` | Tor, протокол почтового ящика, форматы, криптография |
| `crates/core` | личность, переписка, группы, истории, зашифрованная база |
| `crates/guard` | главные ключи вне подкачки и дампов, процесс закрыт от других программ |
| `crates/bluetooth` | обмен по Bluetooth на Linux |
| `crates/translate` | перевод сообщений на устройстве |
| `crates/words` | переводы программ на Rust |
| `crates/bridge` | интерфейс для Kotlin и Swift, его делает UniFFI |
| `crates/mailbox` | программа почтового ящика ([руководство](docs/mailbox.ru.md)) |
| `fuzz` | фаззинг каждого разборщика недоверенных данных |

## Документы

| | |
|---|---|
| [Архитектура](docs/architecture.ru.md) | как всё устроено, в картинках |
| [Спецификация](docs/specification.ru.md) | протокол побайтно и модель угроз |
| [Тестовые векторы](docs/vectors/protocol-v2.json) | для реализаций на других языках |
| [Сравнение](docs/comparison.ru.md) | Tox, Briar, Session, Knit, Signal, WhatsApp |
| [Замеры](docs/benchmark.ru.md) | скорость, память, трафик |
| [Ограничения](docs/limits.ru.md) | от чего Pwnger не защищает |
| [Почтовый ящик](docs/mailbox.ru.md) | как запустить свой |
| [Перевод](docs/translation.ru.md) | как добавить язык |

## Безопасность

Об уязвимости сообщайте закрыто: [SECURITY.md](SECURITY.md).

## Лицензия

[GNU AGPL 3.0](LICENSE) с [дополнительным разрешением](LICENSE-APP-STORE.md), по которому издатель выпускает программу в App Store. В `vendor/` лежат крейты проекта Tor с правками из `patches/`, они под MIT или Apache 2.0. Страны узлов Tor берутся из базы [IPFire Location](https://www.ipfire.org/location), CC BY-SA 4.0.
