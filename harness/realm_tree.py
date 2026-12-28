"""Where every byte of a .realm file belongs.

A file is the header, the nodes that can be reached from the top array, the blocks
in the free list, and, if the file was compacted, a footer. Two kinds of bytes do not
depend on what was stored, but on what was in the memory of the process before:

  - padding: the 0 to 7 bytes between the last element of a node and the next
    multiple of 8
  - free blocks: what is left of older versions

`Tree` finds them, and raises `BadFile` if any other byte has no owner, or two owners.
"""

from __future__ import annotations

import sys
from bisect import bisect_right
from pathlib import Path
from typing import NamedTuple

FILE_HEADER_SIZE = 24
FOOTER_SIZE = 16
FOOTER_MAGIC = (0x3034125237E526C8).to_bytes(8, "little")
NODE_HEADER_SIZE = 8

# Slots of the top array.
FREE_POSITIONS = 3
FREE_SIZES = 4


class BadFile(Exception):
    """The structure of the file is wrong."""


class Extent(NamedTuple):
    """A range of bytes with one owner. Those from `used` on are padding."""

    start: int
    used: int
    end: int
    name: str


class Node:
    """The node (`realm::Array` and others) at `ref`."""

    def __init__(self, data: bytes, ref: int, name: str):
        if ref % 8 or not FILE_HEADER_SIZE <= ref <= len(data) - NODE_HEADER_SIZE:
            raise BadFile(f"{name}: ref {ref} is not in the file")
        flags = data[ref + 4]
        self.has_refs = bool(flags & 0x40)
        self.width = (1 << (flags & 7)) >> 1
        self.len = int.from_bytes(data[ref + 5 : ref + 8], "big")
        width_type = flags >> 3 & 3
        if width_type == 0:  # the width is in bits
            size = (self.len * self.width + 7) // 8
        elif width_type == 1:  # in bytes
            size = self.len * self.width
        elif width_type == 2:  # the length is in bytes
            size = self.len
        else:
            raise BadFile(f"{name}: width type 3")
        if self.has_refs and width_type:
            raise BadFile(f"{name}: refs with width type {width_type}")
        self.data = data
        self.start = ref + NODE_HEADER_SIZE
        used = self.start + size
        self.extent = Extent(ref, used, (used + 7) & ~7, name)
        if self.extent.end > len(data):
            raise BadFile(f"{name}: ends after the file")

    def values(self) -> list[int]:
        """The elements of an array of integers."""
        if self.width == 0:
            return [0] * self.len
        if self.width < 8:
            mask, per_byte = (1 << self.width) - 1, 8 // self.width
            return [
                self.data[self.start + i // per_byte] >> (i % per_byte * self.width) & mask for i in range(self.len)
            ]
        size = self.width // 8
        starts = range(self.start, self.start + self.len * size, size)
        return [int.from_bytes(self.data[at : at + size], "little", signed=True) for at in starts]


class Tree:
    def __init__(self, data: bytes):
        slot = data[23] & 1
        top_ref = int.from_bytes(data[8 * slot : 8 * slot + 8], "little")
        self.extents = [Extent(0, FILE_HEADER_SIZE, FILE_HEADER_SIZE, "header")]
        # The first top ref of a file that was written in one go is all ones, and the real one is in a footer.
        # The first commit after that uses the second top ref, and leaves the footer there.
        footer = len(data) - FOOTER_SIZE
        if data[:8] == b"\xff" * 8 and data[footer + 8 :] == FOOTER_MAGIC:
            self.extents.append(Extent(footer, len(data), len(data), "footer"))
            if not slot:
                top_ref = int.from_bytes(data[footer : footer + 8], "little")
        self.free: list[tuple[int, int]] = []
        if top_ref:
            self._add_nodes(data, top_ref)
        elif len(data) > FILE_HEADER_SIZE:
            self.extents.append(Extent(FILE_HEADER_SIZE, FILE_HEADER_SIZE, len(data), "empty file"))
        self.extents.sort()
        self._check(len(data))

    def _add_nodes(self, data: bytes, top_ref: int) -> None:
        found = {}
        todo = [(top_ref, "top")]
        while todo:
            ref, name = todo.pop()
            if ref in found:
                raise BadFile(f"{name}: the node at {ref} is also {found[ref].extent.name}")
            node = found[ref] = Node(data, ref, name)
            self.extents.append(node.extent)
            if node.has_refs:
                # An odd element is a tagged integer.
                children = [(child, f"{name}[{ndx}]") for ndx, child in enumerate(node.values())]
                todo.extend((child, name) for child, name in children if child and not child & 1)
        top = found[top_ref].values()
        if len(top) > FREE_SIZES and top[FREE_POSITIONS]:
            if not all(top[slot] in found for slot in (FREE_POSITIONS, FREE_SIZES)):
                raise BadFile("the free list is not a node")
            positions, sizes = (found[top[slot]].values() for slot in (FREE_POSITIONS, FREE_SIZES))
            if len(positions) != len(sizes):
                raise BadFile("the free list has more positions than sizes, or fewer")
            self.free = list(zip(positions, sizes))
            # All of a free block is padding.
            self.extents.extend(Extent(at, at, at + size, "free block") for at, size in self.free)

    def _check(self, size: int) -> None:
        at = 0
        for extent in self.extents:
            if extent.start != at:
                what = "has no owner" if extent.start > at else "has two owners"
                raise BadFile(f"offset {min(at, extent.start)} {what} (before {extent.name} at {extent.start})")
            at = extent.end
        if at != size:
            raise BadFile(f"offset {min(at, size)} is where the last {extent.name} ends, but the file has {size} bytes")

    def owner(self, offset: int) -> Extent:
        """What the byte at `offset` belongs to."""
        return self.extents[bisect_right(self.extents, offset, key=lambda extent: extent.start) - 1]

    def without_padding(self, data: bytes) -> bytes:
        """The file with zeros for the padding and the free blocks."""
        masked = bytearray(data)
        for extent in self.extents:
            masked[extent.used : extent.end] = bytes(extent.end - extent.used)
        return bytes(masked)


def self_test(data: bytes) -> tuple[int, int]:
    """Changes each byte of a file, and checks that `without_padding` hides that only for padding.

    Returns how many bytes are compared, and how many are not.
    """
    tree = Tree(data)
    expected = tree.without_padding(data)
    compared = 0
    for offset, byte in enumerate(data):
        changed = data[:offset] + bytes([byte ^ 0x55]) + data[offset + 1 :]
        extent = tree.owner(offset)
        try:
            same = Tree(changed).without_padding(changed) == expected
        except BadFile:
            same = False
        if same != (offset >= extent.used):
            raise AssertionError(f"a change at {offset} in {extent.name} is {'not ' if same else ''}found")
        compared += not same
    return compared, len(data) - compared


def main() -> int:
    for path in sys.argv[1:]:
        data = Path(path).read_bytes()
        try:
            compared, skipped = self_test(data)
        except (AssertionError, BadFile) as exc:
            print(f"  FAIL {Path(path).name}: {exc}")
            return 1
        print(f"  ok   {Path(path).name}: a change is found in {compared} bytes, and {skipped} are padding")
    return 0


if __name__ == "__main__":
    sys.exit(main())
