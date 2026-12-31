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
LOGICAL_SIZE = 2
FREE_POSITIONS = 3
FREE_SIZES = 4
TABLES = 1
# Slots of the array of a table, and of its spec.
TABLE_SPEC = 0
TABLE_CLUSTERS = 2
SPEC_KEYS = 5
# The parts of a column key: the slot in the cluster, the type and the attribute for nullable.
KEY_SLOT_MASK = 0xFFFF
KEY_TYPE_SHIFT = 16
KEY_TYPE_MASK = 0x3F
KEY_NULLABLE = 1 << 26
KEY_DICTIONARY = 1 << 28
TYPE_INT = 0
TYPE_TIMESTAMP = 8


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
        self.is_inner = bool(flags & 0x80)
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
        self.width_type = width_type
        self.data = data
        self.start = ref + NODE_HEADER_SIZE
        # The bits of the last byte that are not in use. The first element is in the lowest bits.
        self.spare_bits = -self.len * self.width % 8 if width_type == 0 else 0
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


def with_null_of(expected: list[int], actual: list[int]) -> list[int]:
    """`actual` with the null value of `expected`, if both have an arbitrary one. Both are nullable integers.

    Such an array has the number that means null in its first element. With a width of 64 bits
    that is any number that is not in the array, and Realm uses the address of a variable on the stack
    (`ArrayIntNull::choose_random_null`). So it is different each time. On ARM the number can have 49 bits: the address has
    48, and a multiple of a number just below 2^32 is added.
    """
    if not expected or not actual or not all(1 << 40 <= values[0] < 1 << 49 for values in (expected, actual)):
        return actual
    # If the new number were already there, a value would become null.
    if expected[0] != actual[0] and expected[0] in actual:
        return actual
    return [expected[0] if value == actual[0] else value for value in actual]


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
        self.nodes: list[Node] = []
        # The nodes that can have a number that means null.
        self.nullable_ints: set[Extent] = set()
        if top_ref:
            self._add_nodes(data, top_ref)
        elif len(data) > FILE_HEADER_SIZE:
            self.extents.append(Extent(FILE_HEADER_SIZE, FILE_HEADER_SIZE, len(data), "empty file"))
        self.extents.sort()
        self._add_lost_nodes(data)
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
            self.nodes.append(node)
            if node.has_refs:
                # An odd element is a tagged integer.
                children = [(child, f"{name}[{ndx}]") for ndx, child in enumerate(node.values())]
                todo.extend((child, name) for child, name in children if child and not child & 1)
        top = found[top_ref].values()
        try:
            for table_ref in found[top[TABLES]].values() if len(top) > TABLES and top[TABLES] else []:
                if table_ref and not table_ref & 1:
                    self._add_nullable_ints(found, found[table_ref].values())
        except (KeyError, IndexError) as exc:
            raise BadFile(f"a table is not complete: {exc!r}") from exc
        # A file can stay bigger than what the last commit uses, which is an odd number like all tagged integers.
        if len(top) > LOGICAL_SIZE and top[LOGICAL_SIZE] & 1:
            size = top[LOGICAL_SIZE] >> 1
            if FILE_HEADER_SIZE <= size < len(data) and not any(extent.name == "footer" for extent in self.extents):
                self.extents.append(Extent(size, size, len(data), "after the logical end"))
        if len(top) > FREE_SIZES and top[FREE_POSITIONS]:
            if not all(top[slot] in found for slot in (FREE_POSITIONS, FREE_SIZES)):
                raise BadFile("the free list is not a node")
            positions, sizes = (found[top[slot]].values() for slot in (FREE_POSITIONS, FREE_SIZES))
            if len(positions) != len(sizes):
                raise BadFile("the free list has more positions than sizes, or fewer")
            self.free = list(zip(positions, sizes))
            # All of a free block is padding.
            self.extents.extend(Extent(at, at, at + size, "free block") for at, size in self.free)

    def _add_nullable_ints(self, found: dict[int, Node], table: list[int]) -> None:
        def add_all(ref: int) -> None:
            node = found[ref]
            if node.has_refs:
                for child in children(node):
                    add_all(child)
            else:
                self.nullable_ints.add(node.extent)

        def children(node: Node) -> list[int]:
            return [child for child in node.values() if child and not child & 1]

        spec = found[table[TABLE_SPEC]].values()
        keys = found[spec[SPEC_KEYS]].values()
        nullable = []
        for key in keys:
            if key & KEY_DICTIONARY:
                # The values of every dictionary are in arrays of mixed values, which have no number that means null.
                continue
            column_type = key >> KEY_TYPE_SHIFT & KEY_TYPE_MASK
            # The seconds of timestamps are always in an array of nullable integers.
            if column_type == TYPE_TIMESTAMP or (column_type == TYPE_INT and key & KEY_NULLABLE):
                nullable.append(key & KEY_SLOT_MASK)
        clusters = [table[TABLE_CLUSTERS]]
        while clusters:
            cluster = found[clusters.pop()]
            values = cluster.values()
            if cluster.is_inner:
                # The first child is the array of the keys.
                clusters.extend(child for child in values[1:] if child and not child & 1)
                continue
            for slot in nullable:
                # The first element of a cluster has the keys of the objects.
                if slot + 1 < len(values) and values[slot + 1]:
                    add_all(values[slot + 1])

    def _add_lost_nodes(self, data: bytes) -> None:
        """Adds the nodes that nothing uses, and that are not free either.

        realm-core forgets to free some, such as when it clears a list of mixed values that had a collection. They are
        still compared, and the free lists of two files are only the same if both have lost the same nodes.
        """
        lost = []
        for before, after in zip(self.extents, self.extents[1:]):
            at = before.end
            while at < after.start:
                node = Node(data, at, "lost node")
                self.nodes.append(node)
                lost.append(node.extent)
                at = node.extent.end
        self.extents = sorted(self.extents + lost)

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
        """The file with zeros for the padding and the free blocks.

        Padding is also the end of the last byte of an array with elements of less than a byte.
        """
        masked = bytearray(data)
        for extent in self.extents:
            masked[extent.used : extent.end] = bytes(extent.end - extent.used)
        for node in self.nodes:
            if node.spare_bits:
                masked[node.extent.used - 1] &= 0xFF >> node.spare_bits
        return bytes(masked)


def comparable(expected: bytes, actual: bytes) -> tuple[bytes, bytes]:
    """Both files without what may differ: the padding, and the numbers that mean null (see `with_null_of`)."""
    expected_tree, actual_tree = Tree(expected), Tree(actual)
    masked = bytearray(actual_tree.without_padding(actual))
    nodes = {node.extent: node for node in expected_tree.nodes}
    for node in actual_tree.nodes:
        other = nodes.get(node.extent)
        if node.extent not in actual_tree.nullable_ints or node.extent not in expected_tree.nullable_ints:
            continue
        if other and all(n.width == 64 and not n.has_refs and n.width_type == 0 for n in (node, other)):
            values = with_null_of(other.values(), node.values())
            masked[node.start : node.extent.used] = b"".join(v.to_bytes(8, "little", signed=True) for v in values)
    return expected_tree.without_padding(expected), bytes(masked)


def null_self_test() -> None:
    a, b = 0x7FFD6FF22763, 0x7FFEF63F5D6B
    assert with_null_of([a, 1, a], [b, 1, b]) == [a, 1, a]
    assert with_null_of([a, 1, a], [b, 1, 2]) == [a, 1, 2]
    assert with_null_of([a, 1, 2], [b, 1, b]) == [a, 1, a]
    assert with_null_of([a, 1, b], [b, 1, a]) == [b, 1, a]
    assert with_null_of([5, 1], [6, 1]) == [6, 1]
    assert with_null_of([a, 1], [6, 1]) == [6, 1]
    # A number of 49 bits means null, one of 50 bits is a value.
    c, d = (1 << 48) + 5, (1 << 49) - 1
    assert with_null_of([c, 1, c], [d, 1, d]) == [c, 1, c]
    assert with_null_of([c, 1], [d + 1, 1]) == [d + 1, 1]


def small_file(column_key: int, values: list[int]) -> bytes:
    """A file with one table that has one object and one column, and `values` as 64-bit integers below that column."""
    data = bytearray(FILE_HEADER_SIZE)

    def add(elements: list[int], has_refs: bool) -> int:
        ref = len(data)
        # Padding at 0 to 3, then the flags (width 64), and the length.
        data.extend(bytes(4) + bytes([has_refs << 6 | 7]) + len(elements).to_bytes(3, "big"))
        data.extend(b"".join(v.to_bytes(8, "little", signed=True) for v in elements))
        return ref

    column = add([add(values, has_refs=False)], has_refs=True)
    clusters = add([1, column], has_refs=True)
    spec = add([0] * SPEC_KEYS + [add([column_key], has_refs=False)], has_refs=True)
    top = add([0, add([add([spec, 0, clusters], has_refs=True)], has_refs=True)], has_refs=True)
    data[0:8] = top.to_bytes(8, "little")
    return bytes(data)


def columns_self_test() -> None:
    """Another number that means null is accepted only in a column whose arrays have one."""
    a, b = 0x7FFD6FF22763, 0x7FFEF63F5D6B
    timestamp, mixed = TYPE_TIMESTAMP << KEY_TYPE_SHIFT, 6 << KEY_TYPE_SHIFT
    collection_list, collection_set = 1 << 27, 1 << 29
    for key, has_null_number in (
        (KEY_NULLABLE, True),
        (KEY_NULLABLE | collection_list, True),
        (KEY_NULLABLE | collection_set, True),
        (timestamp, True),
        (0, False),
        (mixed | KEY_NULLABLE, False),
        (KEY_NULLABLE | KEY_DICTIONARY, False),
        (timestamp | KEY_NULLABLE | KEY_DICTIONARY, False),
    ):
        expected, actual = comparable(small_file(key, [a, 1, a]), small_file(key, [b, 1, b]))
        assert (expected == actual) == has_null_number, f"column key {key:#x}"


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
    null_self_test()
    columns_self_test()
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
