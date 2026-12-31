//! 仮想フォルダの見え方。索引だけを見て答え、ファイルにもDBにも触らない。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use crate::TagName;
use crate::index::{Folder, Image, ImageId, Index, TagId};

pub const TAGGED: &str = "タグあり";
pub const UNTAGGED: &str = "タグなし";

/// 画像が並ぶフォルダ。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FolderId {
    Untagged,
    Tag(TagId),
}

/// 仮想フォルダの中のもの。同じ画像でも、フォルダが違えば別のものとして扱う。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Node {
    Root,
    /// `タグあり`
    Tagged,
    Folder(FolderId),
    Image(FolderId, ImageId),
    /// 外から書き込まれている途中のファイル。番号はマウントしている間だけ有効
    Upload(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attr {
    Folder {
        changed: Option<SystemTime>,
    },
    /// `mtime` は見せる更新日時（1970年からのナノ秒）
    Image {
        size: u64,
        mtime: i64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: Arc<str>,
    pub node: Node,
}

impl Node {
    pub fn parent(self) -> Self {
        match self {
            Self::Root | Self::Tagged | Self::Folder(FolderId::Untagged) => Self::Root,
            Self::Folder(FolderId::Tag(_)) => Self::Tagged,
            Self::Image(folder, _) => Self::Folder(folder),
            // フォルダではないので、親を聞かれることはない
            Self::Upload(_) => Self::Root,
        }
    }

    /// 消せるものか。`タグあり`・`タグなし`・ルートは消せない。
    pub fn is_removable(self) -> bool {
        !matches!(self, Self::Root | Self::Tagged | Self::Folder(FolderId::Untagged))
    }
}

const IMAGE_BITS: u32 = 38;
const TAG_BITS: u32 = 24;
/// 種類を表す最上位の2ビット
const TAG: u64 = 1 << 62;
const IMAGE: u64 = 2 << 62;
const UPLOAD: u64 = 3 << 62;

/// OS に見せる番号（inode など）。番号だけから元に戻せるので、対応表を持たない。
/// 「フォルダ × 画像」ごとに別の番号になる。画像とタグの番号はDBで使い回さないので、この番号も使い回されない。
impl Node {
    /// 桁に収まらない番号は `None`（画像2700億枚、タグ1600万個まで）。
    pub fn number(self) -> Option<u64> {
        let tag_number = |folder| match folder {
            FolderId::Untagged => Some(0),
            FolderId::Tag(t) => u64::try_from(t).ok().filter(|t| (1..1 << TAG_BITS).contains(t)),
        };
        Some(match self {
            Self::Root => 1,
            Self::Tagged => 2,
            Self::Folder(FolderId::Untagged) => 3,
            Self::Folder(folder) => TAG | tag_number(folder)?,
            Self::Image(folder, image) => {
                let image = u64::try_from(image).ok().filter(|i| *i < 1 << IMAGE_BITS)?;
                IMAGE | tag_number(folder)? << IMAGE_BITS | image
            }
            Self::Upload(id) => UPLOAD | id,
        })
    }

    pub fn from_number(number: u64) -> Option<Self> {
        let low = |bits: u32, v: u64| (v & ((1 << bits) - 1)) as i64;
        match number {
            1 => Some(Self::Root),
            2 => Some(Self::Tagged),
            3 => Some(Self::Folder(FolderId::Untagged)),
            n if n & UPLOAD == UPLOAD => Some(Self::Upload(n & !UPLOAD)),
            n if n & IMAGE != 0 => {
                let folder = match low(TAG_BITS, n >> IMAGE_BITS) {
                    0 => FolderId::Untagged,
                    t => FolderId::Tag(t),
                };
                Some(Self::Image(folder, low(IMAGE_BITS, n)))
            }
            n if n & TAG != 0 => Some(Self::Folder(FolderId::Tag(low(TAG_BITS, n)))),
            _ => None,
        }
    }
}

impl Image {
    /// この画像が現れるフォルダ。
    pub fn folders(&self) -> Vec<FolderId> {
        if self.is_untagged() {
            return vec![FolderId::Untagged];
        }
        self.tags.iter().map(|t| FolderId::Tag(*t)).collect()
    }

    pub(crate) fn is_in(&self, folder: FolderId) -> bool {
        match folder {
            FolderId::Untagged => self.is_untagged(),
            FolderId::Tag(t) => self.tags.contains(&t),
        }
    }

    pub(crate) fn nodes(&self, id: ImageId) -> Vec<Node> {
        self.folders().into_iter().map(|f| Node::Image(f, id)).collect()
    }
}

impl Index {
    fn folder(&self, id: FolderId) -> Option<&Folder> {
        match id {
            FolderId::Untagged => Some(self.untagged()),
            FolderId::Tag(tag) => self.tag_folder(tag),
        }
    }

    /// 仮想フォルダの、マウント先からの相対パス。なくなっていれば `None`。
    pub fn folder_path(&self, id: FolderId) -> Option<PathBuf> {
        match id {
            FolderId::Untagged => Some(UNTAGGED.into()),
            FolderId::Tag(tag) => Some(Path::new(TAGGED).join(&**self.tag_name(tag)?)),
        }
    }

    /// フォルダの中から名前で探す。
    pub fn lookup(&self, parent: Node, name: &str) -> Option<Node> {
        match parent {
            Node::Root => match name {
                TAGGED => Some(Node::Tagged),
                UNTAGGED => Some(Node::Folder(FolderId::Untagged)),
                _ => None,
            },
            // 前後の空白と NFC の違いは作成時と同じように吸収する。大文字小文字だけが違う名前は、
            // Windows でだけ受け付ける
            Node::Tagged => self
                .tag(name)
                .filter(|id| {
                    cfg!(windows)
                        || TagName::parse(name).is_ok_and(|n| self.tag_name(*id).is_some_and(|t| **t == *n.as_str()))
                })
                .map(|id| Node::Folder(FolderId::Tag(id))),
            // 表は大文字小文字を区別して並んでいるので、Windows では全体の表で探す
            Node::Folder(id) if cfg!(windows) => self
                .image_named(name)
                .filter(|i| self.image(*i).is_some_and(|image| image.is_in(id)))
                .map(|image| Node::Image(id, image)),
            Node::Folder(id) => self.folder(id)?.get(name).map(|image| Node::Image(id, image)),
            Node::Image(..) | Node::Upload(_) => None,
        }
    }

    /// 名前順の一覧。フォルダでないか、なくなっていれば `None`。
    pub fn list(&self, node: Node) -> Option<Vec<Entry>> {
        match node {
            Node::Root => Some(vec![
                Entry {
                    name: TAGGED.into(),
                    node: Node::Tagged,
                },
                Entry {
                    name: UNTAGGED.into(),
                    node: Node::Folder(FolderId::Untagged),
                },
            ]),
            Node::Tagged => {
                let entry = |(id, name): (TagId, &Arc<str>)| Entry {
                    name: name.clone(),
                    node: Node::Folder(FolderId::Tag(id)),
                };
                let mut out: Vec<_> = self.tags().map(entry).collect();
                out.sort_unstable_by(|a, b| a.name.cmp(&b.name));
                Some(out)
            }
            Node::Folder(id) => {
                let entry = |(name, image): &(Arc<str>, ImageId)| Entry {
                    name: name.clone(),
                    node: Node::Image(id, *image),
                };
                Some(self.folder(id)?.entries().iter().map(entry).collect())
            }
            Node::Image(..) | Node::Upload(_) => None,
        }
    }

    /// 属性。画像は、そのフォルダからなくなっていても答える。
    /// 移動した直後のカーネルは、移動前のフォルダの inode のまま問い合わせてくるためである。
    pub fn attr(&self, node: Node) -> Option<Attr> {
        match node {
            Node::Root | Node::Tagged => Some(Attr::Folder { changed: None }),
            Node::Folder(id) => self.folder(id).map(|f| Attr::Folder { changed: f.changed() }),
            Node::Image(_, id) => self.image(id).map(|i| Attr::Image {
                size: i.size,
                mtime: i.shown_time(),
            }),
            Node::Upload(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn 番号は元に戻せて重ならない() {
        let (tag, image) = ((1 << TAG_BITS) - 1, (1 << IMAGE_BITS) - 1);
        let folders = [
            FolderId::Untagged,
            FolderId::Tag(1),
            FolderId::Tag(2),
            FolderId::Tag(tag),
        ];
        let mut nodes = vec![Node::Root, Node::Tagged, Node::Upload(1), Node::Upload(1 << 40)];
        for f in folders {
            nodes.push(Node::Folder(f));
            nodes.extend([1, 2, 3, image].map(|i| Node::Image(f, i)));
        }
        let numbers: HashSet<_> = nodes.iter().map(|n| n.number().unwrap()).collect();
        assert_eq!(numbers.len(), nodes.len());
        for n in nodes {
            assert_eq!(Node::from_number(n.number().unwrap()), Some(n));
        }
        assert_eq!(Node::Image(FolderId::Untagged, image + 1).number(), None);
        assert_eq!(Node::Folder(FolderId::Tag(tag + 1)).number(), None);
        assert_eq!(Node::from_number(4), None);
    }
}
