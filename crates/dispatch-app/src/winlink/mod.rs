// SPDX-License-Identifier: GPL-3.0-or-later
//! Winlink e-mail: the message format, its compression and login, the exchange of messages with a
//! gateway or another station (B2F), the mailbox on disk, and the connection over the Internet.
//! The exchange itself reads and writes bytes only, so it runs over any link: ARDOP, Mercury, TCP.

pub mod client;
pub mod exchange;
pub mod lzhuf;
pub mod mailbox;
pub mod md5;
pub mod message;
pub mod telnet;

pub use client::{Call, Client, Via};
pub use exchange::{Config, Event, Exchange};
pub use mailbox::{Folder, Mailbox};
pub use message::{Attachment, Message};
