//! inode 番号と `Node` の変換。番号の決め方は `Node::number` にある。

use fuser::INodeNo;
use tagfs_core::Node;

pub(crate) fn encode(node: Node) -> Option<INodeNo> {
    node.number().map(INodeNo)
}

pub(crate) fn decode(ino: INodeNo) -> Option<Node> {
    Node::from_number(ino.0)
}
