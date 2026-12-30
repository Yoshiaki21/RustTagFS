//! inode 番号と `Node` の変換。
//!
//! 番号だけから元に戻せるので、対応表を持たない。「フォルダ × 画像」ごとに別の番号になる。
//! 画像とタグの番号はDBで使い回さないので、inode も使い回されない。

use fuser::INodeNo;
use tagfs_core::{FolderId, Node};

const ROOT: u64 = 1;
const TAGGED: u64 = 2;
const UNTAGGED: u64 = 3;
const IMAGE_BITS: u32 = 38;
const TAG_BITS: u32 = 24;
/// 種類を表す最上位の2ビット
const TAG: u64 = 1 << 62;
const IMAGE: u64 = 2 << 62;
const UPLOAD: u64 = 3 << 62;

/// 桁に収まらない番号は `None`（画像2700億枚、タグ1600万個まで）。
pub(crate) fn encode(node: Node) -> Option<INodeNo> {
    let tag_number = |folder| match folder {
        FolderId::Untagged => Some(0),
        FolderId::Tag(t) => u64::try_from(t).ok().filter(|t| (1..1 << TAG_BITS).contains(t)),
    };
    Some(INodeNo(match node {
        Node::Root => ROOT,
        Node::Tagged => TAGGED,
        Node::Folder(FolderId::Untagged) => UNTAGGED,
        Node::Folder(folder) => TAG | tag_number(folder)?,
        Node::Image(folder, image) => {
            let image = u64::try_from(image).ok().filter(|i| *i < 1 << IMAGE_BITS)?;
            IMAGE | tag_number(folder)? << IMAGE_BITS | image
        }
        Node::Upload(id) => UPLOAD | id,
    }))
}

pub(crate) fn decode(ino: INodeNo) -> Option<Node> {
    let low = |bits: u32, v: u64| (v & ((1 << bits) - 1)) as i64;
    match ino.0 {
        ROOT => Some(Node::Root),
        TAGGED => Some(Node::Tagged),
        UNTAGGED => Some(Node::Folder(FolderId::Untagged)),
        n if n & UPLOAD == UPLOAD => Some(Node::Upload(n & !UPLOAD)),
        n if n & IMAGE != 0 => {
            let folder = match low(TAG_BITS, n >> IMAGE_BITS) {
                0 => FolderId::Untagged,
                t => FolderId::Tag(t),
            };
            Some(Node::Image(folder, low(IMAGE_BITS, n)))
        }
        n if n & TAG != 0 => Some(Node::Folder(FolderId::Tag(low(TAG_BITS, n)))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn 元に戻せて重ならない() {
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
        let numbers: HashSet<_> = nodes.iter().map(|n| encode(*n).unwrap().0).collect();
        assert_eq!(numbers.len(), nodes.len());
        for n in nodes {
            assert_eq!(decode(encode(n).unwrap()), Some(n));
        }
        assert_eq!(encode(Node::Image(FolderId::Untagged, image + 1)), None);
        assert_eq!(encode(Node::Folder(FolderId::Tag(tag + 1))), None);
        assert_eq!(decode(INodeNo(4)), None);
    }
}
