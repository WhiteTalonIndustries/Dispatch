// SPDX-License-Identifier: GPL-3.0-or-later
//! The Winlink mailbox on disk: a folder each for received, waiting, sent and archived messages
//! and drafts, one file per message in Winlink's own format (`MID.b2f`), so other programs can read them.
//! An empty `MID.new` beside a received one means it has not been read.

use super::message::{is_mid, Message};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Folder {
    In,
    Out,
    Sent,
    Archive,
    /// Being written; never sent from here.
    Draft,
}

impl Folder {
    pub const ALL: [Folder; 5] = [Folder::In, Folder::Out, Folder::Sent, Folder::Archive, Folder::Draft];
    pub fn name(self) -> &'static str {
        match self {
            Folder::In => "in",
            Folder::Out => "out",
            Folder::Sent => "sent",
            Folder::Archive => "archive",
            Folder::Draft => "draft",
        }
    }
}

#[derive(Clone)]
pub struct Entry {
    pub folder: Folder,
    pub unread: bool,
    pub msg: Message,
}

pub struct Mailbox {
    dir: PathBuf,
    /// Newest first.
    pub list: Vec<Entry>,
}

impl Mailbox {
    /// Open the mailbox in `dir`; files that are no messages are left alone.
    pub fn open(dir: &Path) -> Mailbox {
        let mut b = Mailbox { dir: dir.into(), list: Vec::new() };
        for folder in Folder::ALL {
            for e in std::fs::read_dir(dir.join(folder.name())).into_iter().flatten().flatten() {
                let p = e.path();
                if p.extension().is_none_or(|x| x != "b2f") {
                    continue;
                }
                if let Some(msg) = std::fs::read(&p).ok().and_then(|d| Message::parse(&d).ok()) {
                    if p.file_stem().is_some_and(|s| *s == *msg.mid) {
                        let unread = p.with_extension("new").exists();
                        b.list.push(Entry { folder, unread, msg });
                    }
                }
            }
        }
        b.sort();
        b
    }

    fn sort(&mut self) {
        self.list.sort_by(|a, b| b.msg.t.total_cmp(&a.msg.t).then(a.msg.mid.cmp(&b.msg.mid)));
    }

    fn path(&self, folder: Folder, mid: &str) -> PathBuf {
        self.dir.join(folder.name()).join(format!("{mid}.b2f"))
    }

    /// Put a message in a folder, on disk before it is in the list.
    pub fn add(&mut self, folder: Folder, msg: Message) -> io::Result<()> {
        if !is_mid(&msg.mid) {
            return Err(io::Error::other("message without a proper number"));
        }
        let p = self.path(folder, &msg.mid);
        std::fs::create_dir_all(self.dir.join(folder.name()))?;
        let unread = folder == Folder::In;
        if unread {
            std::fs::write(p.with_extension("new"), "")?;
        }
        let tmp = p.with_extension("tmp");
        std::fs::write(&tmp, msg.to_bytes())?;
        std::fs::rename(&tmp, &p)?;
        self.list.retain(|e| !(e.folder == folder && e.msg.mid == msg.mid));
        self.list.push(Entry { folder, unread, msg });
        self.sort();
        Ok(())
    }

    pub fn get(&self, folder: Folder, mid: &str) -> Option<&Entry> {
        self.list.iter().find(|e| e.folder == folder && e.msg.mid == mid)
    }

    pub fn set_read(&mut self, folder: Folder, mid: &str) {
        let new = self.path(folder, mid).with_extension("new");
        if let Some(e) = self.list.iter_mut().find(|e| e.folder == folder && e.msg.mid == mid) {
            if std::mem::take(&mut e.unread) {
                let _ = std::fs::remove_file(new);
            }
        }
    }

    pub fn move_to(&mut self, from: Folder, mid: &str, to: Folder) -> io::Result<()> {
        if from == to || self.get(from, mid).is_none() {
            return Ok(());
        }
        self.set_read(from, mid);
        std::fs::create_dir_all(self.dir.join(to.name()))?;
        std::fs::rename(self.path(from, mid), self.path(to, mid))?;
        self.list.retain(|e| !(e.folder == to && e.msg.mid == mid));
        for e in &mut self.list {
            if e.folder == from && e.msg.mid == mid {
                e.folder = to;
            }
        }
        Ok(())
    }

    pub fn delete(&mut self, folder: Folder, mid: &str) -> io::Result<()> {
        if self.get(folder, mid).is_some() {
            self.set_read(folder, mid);
            std::fs::remove_file(self.path(folder, mid))?;
            self.list.retain(|e| !(e.folder == folder && e.msg.mid == mid));
        }
        Ok(())
    }

    /// Messages waiting to be sent.
    pub fn outbox(&self) -> Vec<Message> {
        self.list.iter().filter(|e| e.folder == Folder::Out).map(|e| e.msg.clone()).collect()
    }

    /// Numbers of the messages received and kept.
    pub fn received(&self) -> HashSet<String> {
        self.list
            .iter()
            .filter(|e| matches!(e.folder, Folder::In | Folder::Archive))
            .map(|e| e.msg.mid.clone())
            .collect()
    }

    pub fn unread(&self) -> usize {
        self.list.iter().filter(|e| e.unread).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_through_the_folders() {
        let dir = std::env::temp_dir().join(format!("dispatch-mailbox-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut b = Mailbox::open(&dir);
        let m = Message::new("N0AAA", vec!["W1AW".into()], "Hi", "Text\n", 1.7e9 - 1.7e9 % 60.0);
        let mid = m.mid.clone();
        b.add(Folder::Out, m.clone()).unwrap();
        assert_eq!(Mailbox::open(&dir).outbox(), [m.clone()]);
        b.move_to(Folder::Out, &mid, Folder::Sent).unwrap();
        let mut b = Mailbox::open(&dir);
        assert!(b.outbox().is_empty() && b.get(Folder::Sent, &mid).is_some());
        assert!(!b.received().contains(&mid), "a message to ourselves can still arrive");

        b.add(Folder::In, m).unwrap();
        assert_eq!(Mailbox::open(&dir).unread(), 1);
        b.set_read(Folder::In, &mid);
        b.move_to(Folder::In, &mid, Folder::Archive).unwrap();
        let mut b = Mailbox::open(&dir);
        assert!(b.unread() == 0 && b.received().contains(&mid));
        // a stray file is not a message, and not touched
        let stray = dir.join("in/notes.b2f");
        std::fs::write(&stray, "hello").unwrap();
        b.delete(Folder::Archive, &mid).unwrap();
        b.delete(Folder::Sent, &mid).unwrap();
        assert!(Mailbox::open(&dir).list.is_empty() && stray.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
