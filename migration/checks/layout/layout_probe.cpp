// layout_probe — measure the C++ object layouts the Rust port depends on, on THIS
// toolchain, and print them as Rust constants.
//
// `make layout-check` compiles this with the oracle's exact flags and diffs its
// output against crates/realm-core-rs/src/abi/layout.rs. Any drift (new compiler,
// libstdc++ vs libc++, a member added upstream) fails the gate instead of producing
// a Rust port that reads the wrong field.
//
// Members are protected/private, so access is opened up below. Standard headers
// are included first so the #define cannot touch them.
#include <atomic>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <optional>
#include <string>
#include <vector>
#include <map>
#include <memory>
#include <mutex>
#include <functional>
#include <iostream>
#include <sstream>
#include <unordered_map>
#include <set>
#include <list>
#include <array>
#include <variant>
#include <chrono>
#include <thread>
#include <condition_variable>
#include <limits>
#include <algorithm>
#include <cstring>

#define private public
#define protected public
#include <realm/array_decimal128.hpp>
#include <realm/tokenizer.hpp>
#include <realm/array_blob.hpp>
#include <realm/array_blobs_small.hpp>
#include <realm/array_timestamp.hpp>
#include <realm/array_unsigned.hpp>
#include <realm/array_fixed_bytes.hpp>
#include <realm/mixed.hpp>
#include <realm/array_mixed.hpp>
#include <realm/array_binary.hpp>
#include <realm/array_string_short.hpp>
#include <realm/array_integer.hpp>
#include <realm/bplustree.hpp>
#include <realm/column_integer.hpp>
#include <realm/array_backlink.hpp>
#include <realm/group.hpp>
#include <realm/table.hpp>
#include <realm/obj.hpp>
#include <realm/impl/array_writer.hpp>
#include <realm/impl/output_stream.hpp>
#include <realm/uuid.hpp>
#include <realm/query_value.hpp>
#include <realm/exceptions.hpp>
#include <realm/impl/transact_log.hpp>
#include <realm/path.hpp>
#include <realm/util/to_string.hpp>
#include <realm/util/file_mapper.hpp>
#include <realm/status.hpp>
#include <realm/util/encrypted_file_mapping.hpp>
#include <system_error>
#include <sys/mman.h>
#include <cerrno>
#include <realm/util/thread.hpp>
#include <realm/util/interprocess_condvar.hpp>
#include <realm/util/interprocess_mutex.hpp>
#include <realm/util/backtrace.hpp>
#include <pthread.h>
#include <realm/replication.hpp>
#include <realm/column_binary.hpp>
#include <realm/global_key.hpp>
#include <locale>
#include <realm/impl/cont_transact_hist.hpp>
// backup_restore.hpp has no include guard: reach it once, opened up, through
// db_options.hpp (guarded), which db.hpp includes again below.
#include <realm/db_options.hpp>
#include <ctime>
#include <sys/stat.h>
#include <realm/util/memory_stream.hpp>
#include <realm/geospatial.hpp>
#include <realm/object_converter.hpp>
#include <realm/util/aes_cryptor.hpp>
#include <mutex>
#include <realm/util/compression.hpp>
#include <realm/util/input_stream.hpp>
#include <zlib.h>
#include <sys/statvfs.h>
#include <sys/file.h>
#include <dirent.h>
#include <fcntl.h>
#include <realm/util/uri.hpp>
#include <realm/util/buffer.hpp>
#include <realm/chunked_binary.hpp>
#include <realm/query_expression.hpp>
#include <realm/query_engine.hpp>
#include <realm/table_view.hpp>
#include <realm/sort_descriptor.hpp>
#include <realm/util/serializer.hpp>
#include <realm/group_writer.hpp>
// db.hpp declares `struct ReadLockInfo;` in DB's implicit-private head and
// defines it under `private:`, so `#define private public` alone makes the two
// accesses differ. With `class` spelled `struct` for db.hpp only (all of its
// includes are already in, so their include guards skip them), both are public.
#include <realm/handover_defs.hpp>
#include <realm/impl/changeset_input_stream.hpp>
#include <realm/util/checked_mutex.hpp>
#include <realm/util/functional.hpp>
#include <realm/util/interprocess_condvar.hpp>
#include <realm/util/interprocess_mutex.hpp>
#include <realm/util/encrypted_file_mapping.hpp>
#include <realm/version_id.hpp>
#include <deque>
#define class struct
#include <realm/db.hpp>
#undef class
#include <realm/transaction.hpp>
#undef private
#undef protected

#include <realm/list.hpp>
#include <realm/index_string.hpp>
#include <realm/dictionary.hpp>
#include <realm/set.hpp>
#include <realm/impl/copy_replication.hpp>
#include <realm/util/enum.hpp>
#include <realm/util/timestamp_formatter.hpp>
#include <realm/util/memory_stream.hpp>

#pragma GCC diagnostic ignored "-Winvalid-offsetof"

using namespace realm;
using ClusterNodeState = ClusterNode::State;
using ClusterNodeIteratorState = ClusterNode::IteratorState;
using CascadeLink = CascadeState::Link;

// Explicit instantiation may name a private member: export &DB::m_alloc.
struct DbAllocTag {
    friend SlabAlloc DB::*db_alloc_member(DbAllocTag);
};
template <SlabAlloc DB::*M>
struct DbAllocSteal {
    friend SlabAlloc DB::*db_alloc_member(DbAllocTag)
    {
        return M;
    }
};
template struct DbAllocSteal<&DB::m_alloc>;

// Same trick for DB::m_logger and Transaction::db (both private).
struct DbLoggerTag {
    friend std::shared_ptr<util::Logger> DB::*db_logger_member(DbLoggerTag);
};
template <std::shared_ptr<util::Logger> DB::*M>
struct DbLoggerSteal {
    friend std::shared_ptr<util::Logger> DB::*db_logger_member(DbLoggerTag)
    {
        return M;
    }
};
template struct DbLoggerSteal<&DB::m_logger>;
struct TrDbTag {
    friend DBRef Transaction::*tr_db_member(TrDbTag);
};
template <DBRef Transaction::*M>
struct TrDbSteal {
    friend DBRef Transaction::*tr_db_member(TrDbTag)
    {
        return M;
    }
};
template struct TrDbSteal<&Transaction::db>;
template <class C, class T>
static size_t member_offset(T C::*mp)
{
    alignas(C) static char buf[sizeof(C)];
    return size_t(reinterpret_cast<char*>(&(reinterpret_cast<C*>(buf)->*mp)) - buf);
}

// util::bad_alloc's vtable, to locate both of its vptrs.
extern "C" const char util_invalid_argument_vtable[] asm("_ZTVN5realm4util22ExceptionWithBacktraceISt16invalid_argumentEE");
extern "C" const char util_runtime_error_vtable[] asm("_ZTVN5realm4util22ExceptionWithBacktraceISt13runtime_errorEE");
extern "C" const char util_bad_alloc_vtable[] asm("_ZTVN5realm4util22ExceptionWithBacktraceISt9bad_allocEE");

#define OFF(T, m) std::printf("pub const %s: usize = %zu;\n", #T "_" #m, offsetof(T, m))
#define SZ(T) std::printf("pub const %s_SIZE: usize = %zu;\n", #T, sizeof(T))

// Vtable symbols (COMDAT; this TU emits its own copies, merged at link).
extern "C" const char _ZTVN5realm14ArrayTimestampE[];
extern "C" const char _ZTVN5realm12ArrayIntNullE[];
extern "C" const char _ZTVN5realm12ArrayIntegerE[];
extern "C" const char _ZTVN5realm10ArrayMixedE[];
extern "C" const char _ZTVN5realm5ArrayE[];
extern "C" const char _ZTVN5realm8ArrayRefE[];
extern "C" const char _ZTVN5realm11ArrayBinaryE[];
extern "C" const char _ZTVN5realm15ArraySmallBlobsE[];
extern "C" const char _ZTVN5realm13ArrayBigBlobsE[];
extern "C" const char _ZTVN5realm11ArrayStringE[];
extern "C" const char _ZTVN5realm16ArrayStringShortE[];
extern "C" const char _ZTVN5realm19QueryStateFindFirstE[];
extern "C" const char _ZTVN5realm9BPlusTreeIlEE[];
extern "C" const char _ZTVN5realm9BPlusTreeIlE8LeafNodeE[];

static size_t base_off(const ArrayTimestamp* p)
{
    const Array* a = p;
    return size_t(reinterpret_cast<const char*>(a) - reinterpret_cast<const char*>(p));
}

static size_t base_off(const ArrayDecimal128* p)
{
    const Array* a = p;
    return size_t(reinterpret_cast<const char*>(a) - reinterpret_cast<const char*>(p));
}

int main()
{
    std::printf("// @generated by migration/checks/layout/layout_probe.cpp — do not edit.\n");
    std::printf("// Regenerate with `make layout-check LAYOUT_UPDATE=1`.\n\n");

    // Node / Array (offsets are from the start of the Array object)
    SZ(Array);
    OFF(Array, m_data);
    OFF(Array, m_ref);
    OFF(Array, m_alloc);
    OFF(Array, m_size);
    OFF(Array, m_parent);
    OFF(Array, m_ndx_in_parent);
    OFF(Array, m_missing_parent_update);
    OFF(Array, m_getter);
    OFF(Array, m_vtable);
    OFF(Array, m_lbound);
    OFF(Array, m_ubound);
    OFF(Array, m_width);
    OFF(Array, m_is_inner_bptree_node);
    OFF(Array, m_has_refs);
    OFF(Array, m_context_flag);
    {
        alignas(Array) static char buf[sizeof(Array)];
        Array* a = reinterpret_cast<Array*>(buf);
        const ArrayParent* ap = a;
        std::printf("pub const Array_ARRAYPARENT_BASE: usize = %zu;\n",
                    size_t(reinterpret_cast<const char*>(ap) - reinterpret_cast<const char*>(a)));
    }

    // Allocator
    OFF(Allocator, m_baseline);
    SZ(MemRef);

    // Decimal128 / Mixed
    SZ(Decimal128);
    SZ(Mixed);
    OFF(Mixed, m_type);
    OFF(Mixed, decimal_val);
    std::printf("pub const Mixed_TYPE_DECIMAL: u32 = %d;\n", int(type_Decimal));
    std::printf("pub const OPTIONAL_BID32_SIZE: usize = %zu;\n", sizeof(std::optional<Decimal128::Bid32>));
    std::printf("pub const OPTIONAL_BID64_SIZE: usize = %zu;\n", sizeof(std::optional<Decimal128::Bid64>));

    // Virtual slot (byte offset from the vtable address point) of a member
    // function: an Itanium pointer-to-virtual-member holds 1 + that offset.
    {
        auto pmf = &Allocator::do_free;
        std::uintptr_t words[2];
        std::memcpy(words, &pmf, sizeof(words));
        std::printf("pub const Allocator_do_free_VSLOT: usize = %zu;\n", size_t(words[0] - 1));
    }
    {
        auto pa = &Allocator::do_alloc;
        auto pr = &Allocator::do_realloc;
        std::uintptr_t a[2], r[2];
        std::memcpy(a, &pa, sizeof(a));
        std::memcpy(r, &pr, sizeof(r));
        std::printf("pub const Allocator_do_alloc_VSLOT: usize = %zu;\n", size_t(a[0] - 1));
        std::printf("pub const Allocator_do_realloc_VSLOT: usize = %zu;\n", size_t(r[0] - 1));
    }
    OFF(Allocator, m_is_read_only);
    SZ(Allocator);
    OFF(Allocator, m_ref_translation_ptr);
    OFF(Allocator, m_content_versioning_counter);
    OFF(Allocator, m_storage_versioning_counter);
    OFF(Allocator, m_instance_versioning_counter);
    std::printf("pub const Allocator_section_shift: usize = %d;\n", Allocator::section_shift);
    {
        auto slot = [](auto pmf) {
            std::uintptr_t words[2];
            std::memcpy(words, &pmf, sizeof(words));
            return size_t(words[0] - 1);
        };
        std::printf("pub const Allocator_verify_VSLOT: usize = %zu;\n", slot(&Allocator::verify));
        std::printf("pub const Allocator_do_translate_VSLOT: usize = %zu;\n", slot(&Allocator::do_translate));
        std::printf("pub const Allocator_get_or_add_xover_mapping_VSLOT: usize = %zu;\n",
                    slot(&Allocator::get_or_add_xover_mapping));
    }
    {
        using RefTranslation = Allocator::RefTranslation;
        SZ(RefTranslation);
        OFF(RefTranslation, mapping_addr);
        OFF(RefTranslation, cookie);
        OFF(RefTranslation, lowest_possible_xover_offset);
        OFF(RefTranslation, xover_mapping_addr);
        OFF(RefTranslation, xover_mapping_base);
        OFF(RefTranslation, encrypted_mapping);
        OFF(RefTranslation, xover_encrypted_mapping);
    }
    SZ(LogicError);
    std::printf("pub const Node_initial_capacity: usize = %zu;\n", size_t(Node::initial_capacity));
    std::printf("pub const max_array_size: usize = %zu;\n", size_t(max_array_size));
    std::printf("pub const max_array_payload_aligned: usize = %zu;\n", size_t(max_array_payload_aligned));
    std::printf("pub const ErrorCodes_WrongTransactionState: i32 = %d;\n", int(ErrorCodes::WrongTransactionState));
    SZ(BinaryData);
    std::printf("pub const NodeHeader_type_Normal: i32 = %d;\n", int(NodeHeader::type_Normal));
    std::printf("pub const NodeHeader_type_HasRefs: i32 = %d;\n", int(NodeHeader::type_HasRefs));
    std::printf("pub const NodeHeader_type_InnerBptreeNode: i32 = %d;\n", int(NodeHeader::type_InnerBptreeNode));
    std::printf("pub const NodeHeader_wtype_Bits: i32 = %d;\n", int(NodeHeader::wtype_Bits));
    std::printf("pub const NodeHeader_wtype_Ignore: i32 = %d;\n", int(NodeHeader::wtype_Ignore));
    SZ(ArrayBlob);
    std::printf("pub const ArrayBlob_max_binary_size: usize = %zu;\n", size_t(ArrayBlob::max_binary_size));

    // ArraySmallBlobs
    SZ(ArraySmallBlobs);
    OFF(ArraySmallBlobs, m_offsets);
    OFF(ArraySmallBlobs, m_blob);
    OFF(ArraySmallBlobs, m_nulls);
    SZ(StringData);

    // ArrayDecimal128
    SZ(ArrayDecimal128);
    {
        alignas(ArrayDecimal128) static char buf[sizeof(ArrayDecimal128)];
        std::printf("pub const ArrayDecimal128_ARRAY_BASE: usize = %zu;\n",
                    base_off(reinterpret_cast<ArrayDecimal128*>(buf)));
    }

    // ArrayTimestamp
    SZ(ArrayTimestamp);
    OFF(ArrayTimestamp, m_seconds);
    OFF(ArrayTimestamp, m_nanoseconds);
    {
        alignas(ArrayTimestamp) static char buf[sizeof(ArrayTimestamp)];
        std::printf("pub const ArrayTimestamp_ARRAY_BASE: usize = %zu;\n",
                    base_off(reinterpret_cast<ArrayTimestamp*>(buf)));
    }
    // Vtable address points the ArrayTimestamp constructor installs (the Rust
    // constructor installs the same ones): byte offset of each vptr from the
    // start of its class's _ZTV symbol, read off a constructed object.
    {
        ArrayTimestamp ts(Allocator::get_default());
        auto vp = [&](size_t off) {
            const char* p;
            std::memcpy(&p, reinterpret_cast<const char*>(&ts) + off, sizeof(p));
            return p;
        };
        auto ap = [](const char* vptr, const char* vt) { return size_t(vptr - vt); };
        size_t s = offsetof(ArrayTimestamp, m_seconds), n = offsetof(ArrayTimestamp, m_nanoseconds);
        size_t ab = base_off(&ts);
        const Array* arr0 = &ts;
        const ArrayParent* par0 = arr0;
        const size_t ARRAYPARENT_OFF =
            size_t(reinterpret_cast<const char*>(par0) - reinterpret_cast<const char*>(arr0));
        std::printf("pub const ArrayTimestamp_VT_PAYLOAD: usize = %zu;\n", ap(vp(0), _ZTVN5realm14ArrayTimestampE));
        std::printf("pub const ArrayTimestamp_VT_NODE: usize = %zu;\n", ap(vp(ab), _ZTVN5realm14ArrayTimestampE));
        std::printf("pub const ArrayTimestamp_VT_PARENT: usize = %zu;\n",
                    ap(vp(ab + ARRAYPARENT_OFF), _ZTVN5realm14ArrayTimestampE));
        std::printf("pub const ArrayIntNull_VT_NODE: usize = %zu;\n", ap(vp(s), _ZTVN5realm12ArrayIntNullE));
        std::printf("pub const ArrayIntNull_VT_PARENT: usize = %zu;\n",
                    ap(vp(s + ARRAYPARENT_OFF), _ZTVN5realm12ArrayIntNullE));
        std::printf("pub const ArrayIntNull_VT_PAYLOAD: usize = %zu;\n",
                    ap(vp(s + sizeof(Array)), _ZTVN5realm12ArrayIntNullE));
        std::printf("pub const ArrayInteger_VT_NODE: usize = %zu;\n", ap(vp(n), _ZTVN5realm12ArrayIntegerE));
        std::printf("pub const ArrayInteger_VT_PARENT: usize = %zu;\n",
                    ap(vp(n + ARRAYPARENT_OFF), _ZTVN5realm12ArrayIntegerE));
        std::printf("pub const ArrayInteger_VT_PAYLOAD: usize = %zu;\n",
                    ap(vp(n + sizeof(Array)), _ZTVN5realm12ArrayIntegerE));
    }
    SZ(ArrayIntNull);
    SZ(ArrayInteger);
    SZ(Timestamp);
    OFF(Timestamp, m_seconds);
    OFF(Timestamp, m_nanoseconds);
    OFF(Timestamp, m_is_null);
    {
        auto pmf = &ArrayParent::get_child_ref;
        std::uintptr_t words[2];
        std::memcpy(words, &pmf, sizeof(words));
        std::printf("pub const ArrayParent_get_child_ref_VSLOT: usize = %zu;\n", size_t(words[0] - 1));
    }

    // ArrayFixedBytes<ObjectId, 12> / <UUID, 16> and their Null variants
    SZ(ArrayObjectId);
    SZ(ArrayObjectIdNull);
    SZ(ArrayUUID);
    SZ(ArrayUUIDNull);
    SZ(ObjectId);
    SZ(UUID);
    std::printf("pub const OPTIONAL_OBJECTID_SIZE: usize = %zu;\n", sizeof(std::optional<ObjectId>));
    std::printf("pub const OPTIONAL_UUID_SIZE: usize = %zu;\n", sizeof(std::optional<UUID>));
    std::printf("pub const NodeHeader_wtype_Multiply: i32 = %d;\n", int(NodeHeader::wtype_Multiply));
    OFF(Mixed, id_val);
    OFF(Mixed, uuid_val);
    std::printf("pub const Mixed_TYPE_OBJECTID: u32 = %d;\n", int(Mixed(ObjectId()).m_type));
    std::printf("pub const Mixed_TYPE_UUID: u32 = %d;\n", int(Mixed(UUID()).m_type));
    {
        // The null sentinels array_fixed_bytes.cpp builds at static-init time.
        auto bytes = [](const char* name, const unsigned char* p, size_t n) {
            std::printf("pub const %s: [u8; %zu] = [", name, n);
            for (size_t i = 0; i < n; ++i)
                std::printf("%s0x%02x", i ? ", " : "", p[i]);
            std::printf("];\n");
        };
        ObjectId oid("DEADDEADDEADDEADDEADDEAD");
        UUID uid("DEADBEEF-DEAD-BEEF-DEAD-BEEFDEADBEEF");
        bytes("ObjectId_NULL_SENTINEL", reinterpret_cast<const unsigned char*>(&oid), sizeof(oid));
        bytes("UUID_NULL_SENTINEL", reinterpret_cast<const unsigned char*>(&uid), sizeof(uid));
    }

    // ArrayUnsigned (a Node, not an Array)
    SZ(Node);
    SZ(ArrayUnsigned);
    OFF(ArrayUnsigned, m_width);
    OFF(ArrayUnsigned, m_ubound);

    // ArrayMixed
    SZ(ArrayMixed);
    OFF(ArrayMixed, m_composite);
    OFF(ArrayMixed, m_ints);
    OFF(ArrayMixed, m_int_pairs);
    OFF(ArrayMixed, m_strings);
    OFF(ArrayMixed, m_refs);
    SZ(ArrayString);
    OFF(ArrayString, m_alloc);
    OFF(ArrayString, m_arr);
    SZ(ArrayRef);
    OFF(Mixed, int_val);
    OFF(Mixed, bool_val);
    OFF(Mixed, float_val);
    OFF(Mixed, double_val);
    OFF(Mixed, string_val);
    OFF(Mixed, binary_val);
    OFF(Mixed, date_val);
    OFF(Mixed, link_val);
    OFF(ObjLink, m_obj_key);
    OFF(ObjLink, m_table_key);
    {
        auto pmf = &ArrayParent::update_child_ref;
        std::uintptr_t words[2];
        std::memcpy(words, &pmf, sizeof(words));
        std::printf("pub const ArrayParent_update_child_ref_VSLOT: usize = %zu;\n", size_t(words[0] - 1));
    }
    {
        ArrayMixed am(Allocator::get_default());
        auto vp = [&](size_t off) {
            const char* p;
            std::memcpy(&p, reinterpret_cast<const char*>(&am) + off, sizeof(p));
            return p;
        };
        auto ap = [](const char* vptr, const char* vt) { return size_t(vptr - vt); };
        const Array* arr0 = &am;
        const ArrayParent* par0 = arr0;
        const size_t ab = size_t(reinterpret_cast<const char*>(arr0) - reinterpret_cast<const char*>(&am));
        const size_t po = size_t(reinterpret_cast<const char*>(par0) - reinterpret_cast<const char*>(arr0));
        std::printf("pub const ArrayMixed_ARRAY_BASE: usize = %zu;\n", ab);
        std::printf("pub const ArrayMixed_VT_PAYLOAD: usize = %zu;\n", ap(vp(0), _ZTVN5realm10ArrayMixedE));
        std::printf("pub const ArrayMixed_VT_NODE: usize = %zu;\n", ap(vp(ab), _ZTVN5realm10ArrayMixedE));
        std::printf("pub const ArrayMixed_VT_PARENT: usize = %zu;\n", ap(vp(ab + po), _ZTVN5realm10ArrayMixedE));
        size_t c = offsetof(ArrayMixed, m_composite), r = offsetof(ArrayMixed, m_refs);
        std::printf("pub const Array_VT_NODE: usize = %zu;\n", ap(vp(c), _ZTVN5realm5ArrayE));
        std::printf("pub const Array_VT_PARENT: usize = %zu;\n", ap(vp(c + po), _ZTVN5realm5ArrayE));
        std::printf("pub const ArrayRef_VT_NODE: usize = %zu;\n", ap(vp(r), _ZTVN5realm8ArrayRefE));
        std::printf("pub const ArrayRef_VT_PARENT: usize = %zu;\n", ap(vp(r + po), _ZTVN5realm8ArrayRefE));
    }

    // ArrayBigBlobs::find_all → IntegerColumn::add (inline BPlusTree<int64_t>::insert)
    OFF(BPlusTreeBase, m_size);
    {
        alignas(BPlusTree<int64_t>::LeafNode) static char lbuf[sizeof(BPlusTree<int64_t>::LeafNode)];
        auto* leaf = reinterpret_cast<BPlusTree<int64_t>::LeafNode*>(lbuf);
        BPlusTreeNode* node = leaf;
        ArrayInteger* arr = leaf;
        std::printf("pub const BPlusTreeInt_LeafNode_NODE_BASE: usize = %zu;\n",
                    size_t(reinterpret_cast<char*>(node) - lbuf));
        std::printf("pub const BPlusTreeInt_LeafNode_ARRAY_BASE: usize = %zu;\n",
                    size_t(reinterpret_cast<char*>(arr) - lbuf));
    }

    // ArrayBinary (placement-new ArraySmallBlobs / ArrayBigBlobs in m_storage)
    SZ(ArrayBinary);
    OFF(ArrayBinary, m_alloc);
    OFF(ArrayBinary, m_arr);
    OFF(ArrayBinary, m_storage);
    OFF(ArrayBinary, m_is_big);
    SZ(ArrayBigBlobs);
    OFF(ArrayBigBlobs, m_nullable);
    {
        auto vpo = [](const void* obj, size_t off) {
            const char* p;
            std::memcpy(&p, reinterpret_cast<const char*>(obj) + off, sizeof(p));
            return p;
        };
        alignas(Array) static char pbuf[sizeof(Array)];
        Array* pa = reinterpret_cast<Array*>(pbuf);
        const ArrayParent* pp = pa;
        const size_t po = size_t(reinterpret_cast<const char*>(pp) - reinterpret_cast<const char*>(pa));
        ArrayBinary ab(Allocator::get_default());
        std::printf("pub const ArrayBinary_VT_PAYLOAD: usize = %zu;\n",
                    size_t(vpo(&ab, 0) - _ZTVN5realm11ArrayBinaryE));
        const size_t st = offsetof(ArrayBinary, m_storage);
        std::printf("pub const ArraySmallBlobs_VT_NODE: usize = %zu;\n",
                    size_t(vpo(&ab, st) - _ZTVN5realm15ArraySmallBlobsE));
        std::printf("pub const ArraySmallBlobs_VT_PARENT: usize = %zu;\n",
                    size_t(vpo(&ab, st + po) - _ZTVN5realm15ArraySmallBlobsE));
        ArrayBigBlobs bb(Allocator::get_default(), true);
        std::printf("pub const ArrayBigBlobs_VT_NODE: usize = %zu;\n",
                    size_t(vpo(&bb, 0) - _ZTVN5realm13ArrayBigBlobsE));
        std::printf("pub const ArrayBigBlobs_VT_PARENT: usize = %zu;\n",
                    size_t(vpo(&bb, po) - _ZTVN5realm13ArrayBigBlobsE));
    }

    // ArrayStringShort
    SZ(ArrayStringShort);
    OFF(ArrayStringShort, m_nullable);

    // ArrayString (placement-new leaf accessor in m_storage)
    OFF(ArrayString, m_type);
    OFF(ArrayString, m_storage);
    OFF(ArrayString, m_spec);
    OFF(ArrayString, m_col_ndx);
    OFF(ArrayString, m_nullable);
    OFF(ArrayString, m_string_enum_values);
    {
        ArrayString as(Allocator::get_default());
        const char* p;
        std::memcpy(&p, &as, sizeof(p));
        std::printf("pub const ArrayString_VT_PAYLOAD: usize = %zu;\n", size_t(p - _ZTVN5realm11ArrayStringE));
        std::memcpy(&p, reinterpret_cast<const char*>(&as) + offsetof(ArrayString, m_storage), sizeof(p));
        std::printf("pub const ArrayStringShort_VT_NODE: usize = %zu;\n", size_t(p - _ZTVN5realm16ArrayStringShortE));
        std::memcpy(&p, reinterpret_cast<const char*>(&as) + offsetof(ArrayString, m_storage) + 56, sizeof(p));
        std::printf("pub const ArrayStringShort_VT_PARENT: usize = %zu;\n", size_t(p - _ZTVN5realm16ArrayStringShortE));
    }

    // ArrayIntNull::find_first<Equal> → QueryStateFindFirst on the stack
    SZ(QueryStateFindFirst);
    OFF(QueryStateFindFirst, m_minmax_key);
    OFF(QueryStateFindFirst, m_key_offset);
    OFF(QueryStateFindFirst, m_key_values);
    OFF(QueryStateFindFirst, m_match_count);
    OFF(QueryStateFindFirst, m_limit);
    OFF(QueryStateFindFirst, m_source_column);
    OFF(QueryStateFindFirst, m_state);
    {
        QueryStateFindFirst st;
        const char* p;
        std::memcpy(&p, &st, sizeof(p));
        std::printf("pub const QueryStateFindFirst_VT: usize = %zu;\n", size_t(p - _ZTVN5realm19QueryStateFindFirstE));
        bool (QueryStateBase::*pmf)(size_t) noexcept = &QueryStateBase::match;
        std::uintptr_t words[2];
        std::memcpy(words, &pmf, sizeof(words));
        std::printf("pub const QueryStateBase_match_VSLOT: usize = %zu;\n", size_t(words[0] - 1));
    }
    // ArrayBacklink: a BPlusTree<int64_t> built on the stack (its constructor is
    // inline), the Cluster/Table/Group/CascadeState fields nullify_fwd_links reads.
    {
        using BT = BPlusTree<int64_t>;
        std::printf("pub const BPlusTreeInt_SIZE: usize = %zu;\n", sizeof(BT));
        OFF(BPlusTreeBase, m_root);
        OFF(BPlusTreeBase, m_alloc);
        OFF(BPlusTreeBase, m_parent);
        OFF(BPlusTreeBase, m_ndx_in_parent);
        OFF(BPlusTreeBase, m_cached_leaf_begin);
        OFF(BPlusTreeBase, m_cached_leaf_end);
        std::printf("pub const BPlusTreeInt_m_leaf_cache: usize = %zu;\n", offsetof(BT, m_leaf_cache));
        OFF(BPlusTreeNode, m_tree);
        BT t(Allocator::get_default());
        const char* base = reinterpret_cast<const char*>(&t);
        auto vp = [&](size_t off) {
            const char* p;
            std::memcpy(&p, base + off, sizeof(p));
            return p;
        };
        size_t lc = offsetof(BT, m_leaf_cache);
        const BT::LeafNode* leaf = &t.m_leaf_cache;
        const ArrayInteger* la = leaf;
        const ArrayPayload* lp = leaf;
        const ArrayParent* lpar = static_cast<const Array*>(la);
        auto rel = [&](const void* q) { return size_t(reinterpret_cast<const char*>(q) - base); };
        std::printf("pub const BPlusTreeInt_LeafNode_PAYLOAD_BASE: usize = %zu;\n", rel(lp) - lc);
        std::printf("pub const BPlusTreeInt_VT: usize = %zu;\n", size_t(vp(0) - _ZTVN5realm9BPlusTreeIlEE));
        std::printf("pub const BPlusTreeInt_LeafNode_VT_NODE: usize = %zu;\n",
                    size_t(vp(lc) - _ZTVN5realm9BPlusTreeIlE8LeafNodeE));
        std::printf("pub const BPlusTreeInt_LeafNode_VT_ARRAY: usize = %zu;\n",
                    size_t(vp(rel(la)) - _ZTVN5realm9BPlusTreeIlE8LeafNodeE));
        std::printf("pub const BPlusTreeInt_LeafNode_VT_PARENT: usize = %zu;\n",
                    size_t(vp(rel(lpar)) - _ZTVN5realm9BPlusTreeIlE8LeafNodeE));
        std::printf("pub const BPlusTreeInt_LeafNode_VT_PAYLOAD: usize = %zu;\n",
                    size_t(vp(rel(lp)) - _ZTVN5realm9BPlusTreeIlE8LeafNodeE));
        auto slot = [](auto pmf) {
            std::uintptr_t words[2];
            std::memcpy(words, &pmf, sizeof(words));
            return size_t(words[0] - 1);
        };
        std::printf("pub const BPlusTreeNode_get_ref_VSLOT: usize = %zu;\n", slot(&BPlusTreeNode::get_ref));
        std::printf("pub const BPlusTreeNode_bp_set_parent_VSLOT: usize = %zu;\n", slot(&BPlusTreeNode::bp_set_parent));
        std::printf("pub const BPlusTreeNode_get_node_size_VSLOT: usize = %zu;\n", slot(&BPlusTreeNode::get_node_size));
        std::printf("pub const BPlusTreeNode_bptree_access_VSLOT: usize = %zu;\n", slot(&BPlusTreeNode::bptree_access));
        std::printf("pub const BPlusTreeNode_bptree_traverse_VSLOT: usize = %zu;\n",
                    slot(&BPlusTreeNode::bptree_traverse));
    }
    {
        alignas(ArrayBacklink) static char bbuf[sizeof(ArrayBacklink)];
        auto* bl = reinterpret_cast<ArrayBacklink*>(bbuf);
        const Array* arr = bl;
        std::printf("pub const ArrayBacklink_ARRAY_BASE: usize = %zu;\n",
                    size_t(reinterpret_cast<const char*>(arr) - bbuf));
        alignas(Cluster) static char cbuf[sizeof(Cluster)];
        auto* cl = reinterpret_cast<Cluster*>(cbuf);
        const ArrayParent* cp = cl;
        std::printf("pub const Cluster_ARRAYPARENT_BASE: usize = %zu;\n",
                    size_t(reinterpret_cast<const char*>(cp) - cbuf));
    }
    SZ(ClusterNode);
    SZ(Cluster);
    OFF(ClusterNode, m_tree_top);
    OFF(ClusterNode, m_keys);
    OFF(ClusterNode, m_offset);
    SZ(ClusterNodeState);
    OFF(ClusterNodeState, mem);
    OFF(ClusterNodeState, index);
    SZ(ClusterNodeIteratorState);
    OFF(ClusterNodeIteratorState, m_key_offset);
    OFF(ClusterNodeIteratorState, m_current_index);
    OFF(Table, m_key);
    OFF(Table, m_clusters);
    std::printf("pub const Group_m_notify_handler_impl: usize = %zu;\n",
                offsetof(Group, m_notify_handler) + offsetof(util::UniqueFunction<void(const Group::CascadeNotification&)>, impl));
    OFF(CascadeState, m_to_be_nullified);
    OFF(CascadeState, m_group);
    SZ(CascadeLink);
    OFF(CascadeLink, origin_table);
    OFF(CascadeLink, origin_col_key);
    OFF(CascadeLink, origin_key);
    OFF(CascadeLink, old_target_link);
    SZ(Obj);
    OFF(Obj, m_table);
    OFF(Obj, m_mem);
    OFF(Obj, m_row_ndx);
    OFF(Obj, m_storage_version);
    OFF(Obj, m_version_counter);
    OFF(Obj, m_valid);
    // Spec (spec.cpp)
    SZ(Spec);
    OFF(Spec, m_top);
    OFF(Spec, m_types);
    OFF(Spec, m_names);
    OFF(Spec, m_attr);
    OFF(Spec, m_enumkeys);
    OFF(Spec, m_keys);
    OFF(Spec, m_num_public_columns);
    std::printf("pub const col_type_BackLink: i64 = %d;\n", int(col_type_BackLink));
    std::printf("pub const col_type_Link: i64 = %d;\n", int(col_type_Link));
    std::printf("pub const col_attr_List: i64 = %d;\n", int(col_attr_List));
    std::printf("pub const Table_max_column_name_length: usize = %zu;\n", size_t(Table::max_column_name_length));
    std::printf("pub const ErrorCodes_InvalidName: i32 = %d;\n", int(ErrorCodes::InvalidName));
    std::printf("pub const ErrorCodes_MalformedJson: i32 = %d;\n", int(ErrorCodes::MalformedJson));
    SZ(InvalidArgument);
    std::printf("pub const STD_STRING_SIZE: usize = %zu;\n", sizeof(std::string));

    // TableRef / ConstTableRef
    SZ(TableRef);
    OFF(ConstTableRef, m_table);
    OFF(ConstTableRef, m_instance_version);
    OFF(Table, m_alloc);
    OFF(Table, m_cookie);
    std::printf("pub const ErrorCodes_InvalidTableRef: i32 = %d;\n", int(ErrorCodes::InvalidTableRef));
    SZ(InvalidTableRef);

    // Array (array.cpp): the per-width VTable of pointer-to-member functions,
    // QueryState classes, ArrayWriterBase.
    {
        auto slot = [](auto pmf) {
            std::uintptr_t words[2];
            std::memcpy(words, &pmf, sizeof(words));
            return size_t(words[0] - 1);
        };
        using ArrayVTable = Array::VTable;
        SZ(ArrayVTable);
        OFF(ArrayVTable, getter);
        OFF(ArrayVTable, chunk_getter);
        OFF(ArrayVTable, setter);
        OFF(ArrayVTable, finder);
        std::printf("pub const cond_Equal: usize = %d;\n", int(cond_Equal));
        std::printf("pub const cond_NotEqual: usize = %d;\n", int(cond_NotEqual));
        std::printf("pub const cond_Greater: usize = %d;\n", int(cond_Greater));
        std::printf("pub const cond_Less: usize = %d;\n", int(cond_Less));
        std::printf("pub const cond_VTABLE_FINDER_COUNT: usize = %d;\n", int(cond_VTABLE_FINDER_COUNT));
        std::printf("pub const QueryStateBase_match_mixed_VSLOT: usize = %zu;\n",
                    slot(static_cast<bool (QueryStateBase::*)(size_t, Mixed)>(&QueryStateBase::match)));
        std::printf("pub const ArrayWriterBase_write_array_VSLOT: usize = %zu;\n",
                    slot(&_impl::ArrayWriterBase::write_array));
        SZ(QueryStateCount);
        using QueryStateFindAllVec = QueryStateFindAll<std::vector<ObjKey>>;
        SZ(QueryStateFindAllVec);
        OFF(QueryStateFindAllVec, m_keys);
        using QueryStateFindAllCol = QueryStateFindAll<IntegerColumn>;
        OFF(QueryStateFindAllCol, m_keys);
        std::printf("pub const Mixed_TYPE_INT: i32 = %d;\n", int(type_Int) + 1);
        std::printf("pub const Array_header_size: usize = %zu;\n", size_t(Array::header_size));
        std::printf("pub const Array_initial_capacity: usize = %zu;\n", size_t(Array::initial_capacity));
    }
    {
        // unicode.cpp: std::string (libstdc++ SSO) and util::Optional<std::string>
        // are built in Rust and returned through sret. The std headers come
        // before the private->public #define, so the members are found by
        // scanning objects for known values instead of offsetof.
        auto find_word = [](const void* obj, size_t size, uintptr_t value) {
            for (size_t off = 0; off + sizeof(uintptr_t) <= size; off += sizeof(uintptr_t)) {
                uintptr_t w;
                std::memcpy(&w, static_cast<const char*>(obj) + off, sizeof(w));
                if (w == value)
                    return off;
            }
            return size_t(-1);
        };
        std::string shrt("abc");
        std::string lng(100, 'x');
        lng.reserve(200); // capacity != size, so the two words are told apart
        std::printf("pub const StdString_SIZE: usize = %zu;\n", sizeof(std::string));
        std::printf("pub const StdString_ptr: usize = %zu;\n",
                    find_word(&lng, sizeof(lng), reinterpret_cast<uintptr_t>(lng.data())));
        std::printf("pub const StdString_len: usize = %zu;\n", find_word(&lng, sizeof(lng), 100));
        std::printf("pub const StdString_local_buf: usize = %zu;\n",
                    size_t(shrt.data() - reinterpret_cast<const char*>(&shrt)));
        std::printf("pub const StdString_local_capacity: usize = %zu;\n", std::string().capacity());
        std::printf("pub const StdString_heap_capacity: usize = %zu;\n",
                    find_word(&lng, sizeof(lng), lng.capacity()));
        using OptStr = util::Optional<std::string>;
        alignas(OptStr) unsigned char buf[sizeof(OptStr)];
        std::memset(buf, 0, sizeof(buf));
        auto* o = new (buf) OptStr();
        o->emplace("abc");
        size_t engaged = size_t(-1);
        for (size_t k = sizeof(std::string); k < sizeof(OptStr); ++k)
            if (buf[k] == 1)
                engaged = k;
        o->~OptStr();
        std::printf("pub const OptionalStdString_SIZE: usize = %zu;\n", sizeof(OptStr));
        std::printf("pub const OptionalStdString_engaged: usize = %zu;\n", engaged);
    }
    {
        // impl/output_stream.cpp
        using _impl::OutputStream;
        SZ(OutputStream);
        OFF(OutputStream, m_next_ref);
        std::ostringstream os;
        OutputStream out(os);
        size_t m_out = size_t(-1);
        for (size_t off = 0; off + sizeof(void*) <= sizeof(out); off += sizeof(void*)) {
            void* w;
            std::memcpy(&w, reinterpret_cast<char*>(&out) + off, sizeof(w));
            if (w == static_cast<void*>(static_cast<std::ostream*>(&os)))
                m_out = off;
        }
        std::printf("pub const OutputStream_m_out: usize = %zu;\n", m_out);
        std::printf("pub const std_overflow_error_SIZE: usize = %zu;\n", sizeof(std::overflow_error));
        SZ(InvalidUUIDString);
    }
    {
        // query_value.cpp
        SZ(TypeOfValue);
        using QPInvalidQueryArgError = query_parser::InvalidQueryArgError;
        std::printf("pub const InvalidQueryArgError_SIZE: usize = %zu;\n", sizeof(QPInvalidQueryArgError));
        std::printf("pub const ErrorCodes_InvalidQueryArg: i32 = %d;\n", int(ErrorCodes::InvalidQueryArg));
        std::printf("pub const DataType_List: i32 = %d;\n", int(type_List));
        std::printf("pub const DataType_Dictionary: i32 = %d;\n", int(type_Dictionary));
    }
    {
        // util/base64.cpp: std::optional<std::vector<char>> through sret
        using OptVec = std::optional<std::vector<char>>;
        alignas(OptVec) unsigned char buf[sizeof(OptVec)];
        std::memset(buf, 0, sizeof(buf));
        auto* o = new (buf) OptVec();
        o->emplace(3);
        size_t engaged = size_t(-1);
        for (size_t k = sizeof(std::vector<char>); k < sizeof(OptVec); ++k)
            if (buf[k] == 1)
                engaged = k;
        void* words[3];
        std::memcpy(words, buf, sizeof(words));
        bool order = words[0] == (*o)->data() && words[1] == (*o)->data() + 3 && words[2] == (*o)->data() + (*o)->capacity();
        o->~OptVec();
        std::printf("pub const OptionalVectorChar_SIZE: usize = %zu;\n", sizeof(OptVec));
        std::printf("pub const OptionalVectorChar_engaged: usize = %zu;\n", engaged);
        std::printf("pub const VectorChar_begin_end_cap: bool = %s;\n", order ? "true" : "false");
    }
    {
        // impl/transact_log.cpp: TransactLogEncoder writes into a TransactLogStream
        using _impl::TransactLogEncoder;
        using _impl::TransactLogStream;
        SZ(TransactLogEncoder);
        // m_stream is a reference member: find it by value in a live encoder.
        struct NullStream : TransactLogStream {
            void transact_log_reserve(size_t, char**, char**) override {}
            void transact_log_append(const char*, size_t, char**, char**) override {}
        } ns;
        TransactLogEncoder enc(ns);
        char buf[4];
        enc.set_buffer(buf, buf + 4);
        size_t m_stream = size_t(-1);
        for (size_t off = 0; off + sizeof(void*) <= sizeof(enc); off += sizeof(void*)) {
            void* w;
            std::memcpy(&w, reinterpret_cast<char*>(&enc) + off, sizeof(w));
            if (w == static_cast<void*>(static_cast<TransactLogStream*>(&ns)))
                m_stream = off;
        }
        std::printf("pub const TransactLogEncoder_m_stream: usize = %zu;\n", m_stream);
        OFF(TransactLogEncoder, m_transact_log_free_begin);
        OFF(TransactLogEncoder, m_transact_log_free_end);
        // Itanium: a pointer to a virtual member is 1 + its byte offset in the vtable.
        auto pm = &TransactLogStream::transact_log_reserve;
        size_t pm_word;
        std::memcpy(&pm_word, &pm, sizeof(pm_word));
        std::printf("pub const TransactLogStream_vt_transact_log_reserve: usize = %zu;\n", pm_word - 1);
        std::printf("pub const TransactLogEncoder_max_numbers_per_chunk: usize = %d;\n",
                    int(TransactLogEncoder::max_numbers_per_chunk));
        SZ(StableIndex);
        OFF(StableIndex, m_salt);
        SZ(Exception);
        std::printf("pub const ErrorCodes_BadChangeset: i32 = %d;\n", int(ErrorCodes::BadChangeset));
        std::printf("pub const Instruction_SelectTable: i64 = %d;\n", int(_impl::instr_SelectTable));
        std::printf("pub const Instruction_SelectCollection: i64 = %d;\n", int(_impl::instr_SelectCollection));
        std::printf("pub const Instruction_SelectCollectionByPath: i64 = %d;\n",
                    int(_impl::instr_SelectCollectionByPath));
    }
    {
        // util/to_string.cpp: Printable and the std streams it formats into
        using util::Printable;
        SZ(Printable);
        OFF(Printable, m_type);
        OFF(Printable, m_uint);
        std::printf("pub const Printable_m_string_len: usize = %zu;\n", offsetof(Printable, m_string));
        std::printf("pub const Printable_m_callback_data: usize = %zu;\n",
                    offsetof(Printable, m_callback) + offsetof(Printable::Callback, data));
        std::printf("pub const Printable_m_callback_fn: usize = %zu;\n",
                    offsetof(Printable, m_callback) + offsetof(Printable::Callback, fn));
        std::printf("pub const Printable_Type_Bool: i32 = %d;\n", int(Printable::Type::Bool));
        std::printf("pub const Printable_Type_Int: i32 = %d;\n", int(Printable::Type::Int));
        std::printf("pub const Printable_Type_Uint: i32 = %d;\n", int(Printable::Type::Uint));
        std::printf("pub const Printable_Type_Double: i32 = %d;\n", int(Printable::Type::Double));
        std::printf("pub const Printable_Type_String: i32 = %d;\n", int(Printable::Type::String));
        std::printf("pub const Printable_Type_Callback: i32 = %d;\n", int(Printable::Type::Callback));
        {
            std::string_view sv("ab");
            Printable pr(sv.data());
            const char* w;
            std::memcpy(&w, reinterpret_cast<char*>(&pr) + offsetof(Printable, m_string) + sizeof(size_t), sizeof(w));
            size_t n;
            std::memcpy(&n, reinterpret_cast<char*>(&pr) + offsetof(Printable, m_string), sizeof(n));
            std::printf("pub const StringView_len_then_ptr: bool = %s;\n", (n == 2 && w == sv.data()) ? "true" : "false");
        }
        std::stringstream ss;
        std::printf("pub const StdStringstream_SIZE: usize = %zu;\n", sizeof(ss));
        std::printf("pub const StdStringstream_ostream: usize = %zu;\n",
                    size_t(reinterpret_cast<char*>(static_cast<std::ostream*>(&ss)) - reinterpret_cast<char*>(&ss)));
        std::printf("pub const StdStringstream_ios: usize = %zu;\n",
                    size_t(reinterpret_cast<char*>(static_cast<std::ios*>(&ss)) - reinterpret_cast<char*>(&ss)));
        std::ostringstream os;
        std::printf("pub const StdOstringstream_SIZE: usize = %zu;\n", sizeof(os));
        std::printf("pub const StdOstringstream_ostream: usize = %zu;\n",
                    size_t(reinterpret_cast<char*>(static_cast<std::ostream*>(&os)) - reinterpret_cast<char*>(&os)));
        std::printf("pub const StdOstringstream_ios: usize = %zu;\n",
                    size_t(reinterpret_cast<char*>(static_cast<std::ios*>(&os)) - reinterpret_cast<char*>(&os)));
        // ios_base::_M_exception: set a distinctive mask and find it.
        std::ios* ios = &os;
        auto find_int = [&](int v) {
            for (size_t off = 0; off + sizeof(int) <= sizeof(std::ios_base); off += sizeof(int)) {
                int w;
                std::memcpy(&w, reinterpret_cast<char*>(static_cast<std::ios_base*>(ios)) + off, sizeof(w));
                if (w == v)
                    return off;
            }
            return size_t(-1);
        };
        ios->exceptions(std::ios_base::failbit | std::ios_base::badbit);
        size_t e1 = find_int(int(std::ios_base::failbit | std::ios_base::badbit));
        ios->exceptions(std::ios_base::eofbit | std::ios_base::badbit);
        size_t e2 = find_int(int(std::ios_base::eofbit | std::ios_base::badbit));
        ios->exceptions(std::ios_base::goodbit);
        std::printf("pub const IosBase_M_exception: usize = %zu;\n", e1 == e2 ? e1 : size_t(-1));
        ios->setstate(std::ios_base::eofbit);
        std::printf("pub const IosBase_M_streambuf_state: usize = %zu;\n", find_int(int(std::ios_base::eofbit)));
        ios->clear();
        ios->width(12345);
        size_t wo = size_t(-1);
        for (size_t off = 0; off + 8 <= sizeof(std::ios_base); off += 8) {
            long w;
            std::memcpy(&w, reinterpret_cast<char*>(static_cast<std::ios_base*>(ios)) + off, 8);
            if (w == 12345)
                wo = off;
        }
        std::printf("pub const IosBase_M_width: usize = %zu;\n", wo);
        std::printf("pub const IosBase_failbit_badbit: i32 = %d;\n", int(std::ios_base::failbit | std::ios_base::badbit));
    }
    {
        // util/file_mapper.cpp: FileAttributes, and the exceptions it throws
        using util::FileAttributes;
        SZ(FileAttributes);
        OFF(FileAttributes, fd);
        OFF(FileAttributes, access);
        OFF(FileAttributes, encryption);
        std::printf("pub const File_access_ReadOnly: i32 = %d;\n", int(util::File::access_ReadOnly));
        std::printf("pub const File_access_ReadWrite: i32 = %d;\n", int(util::File::access_ReadWrite));
        std::printf("pub const EncryptedFileMapping_SIZE: usize = %zu;\n", sizeof(util::EncryptedFileMapping));
        std::printf("pub const EncryptedFileMapping_m_observer: usize = %zu;\n", offsetof(util::EncryptedFileMapping, m_observer));
        SZ(SystemError);
        using StatusErrorInfo = Status::ErrorInfo;
        SZ(StatusErrorInfo);
        OFF(StatusErrorInfo, m_refs);
        OFF(StatusErrorInfo, m_reason);
        SZ(AddressSpaceExhausted);
        std::printf("pub const ErrorCodes_SystemError: i32 = %d;\n", int(ErrorCodes::SystemError));
        std::printf("pub const ErrorCodes_AddressSpaceExhausted: i32 = %d;\n", int(ErrorCodes::AddressSpaceExhausted));
        std::printf("pub const StdSystemError_SIZE: usize = %zu;\n", sizeof(std::system_error));
        {
            std::system_error se(7, std::generic_category(), "x");
            size_t code_off = size_t(-1);
            for (size_t off = 0; off + 16 <= sizeof(se); off += 8) {
                int v;
                const std::error_category* c;
                std::memcpy(&v, reinterpret_cast<char*>(&se) + off, sizeof(v));
                std::memcpy(&c, reinterpret_cast<char*>(&se) + off + 8, sizeof(c));
                if (v == 7 && c == &std::generic_category())
                    code_off = off;
            }
            std::printf("pub const StdSystemError_code: usize = %zu;\n", code_off);
        }
        {
            auto pm = &std::error_category::message;
            size_t w;
            std::memcpy(&w, &pm, sizeof(w));
            std::printf("pub const ErrorCategory_vt_message: usize = %zu;\n", w - 1);
        }
        std::printf("pub const PROT_READ: i32 = %d;\npub const PROT_WRITE: i32 = %d;\n", PROT_READ, PROT_WRITE);
        std::printf("pub const MAP_SHARED: i32 = %d;\npub const MAP_PRIVATE: i32 = %d;\n", MAP_SHARED, MAP_PRIVATE);
        std::printf("pub const MAP_FIXED: i32 = %d;\npub const MAP_ANON: i32 = %d;\n", MAP_FIXED, MAP_ANON);
        std::printf("pub const MS_SYNC: i32 = %d;\n", MS_SYNC);
        std::printf("pub const EAGAIN: i32 = %d;\npub const EMFILE: i32 = %d;\n", EAGAIN, EMFILE);
        std::printf("pub const ENOMEM: i32 = %d;\npub const EINTR: i32 = %d;\n", ENOMEM, EINTR);
    }
    {
        // util/thread.cpp: the pthread objects it initialises, the error codes
        // it classifies, and util::bad_alloc (ExceptionWithBacktrace<std::bad_alloc>).
        using util::Mutex;
        using util::CondVar;
        using RobustMutexNotRecoverable = util::RobustMutex::NotRecoverable;
        SZ(Mutex);
        SZ(CondVar);
        SZ(RobustMutexNotRecoverable);
        std::printf("pub const PthreadMutexattr_SIZE: usize = %zu;\n", sizeof(pthread_mutexattr_t));
        std::printf("pub const PthreadCondattr_SIZE: usize = %zu;\n", sizeof(pthread_condattr_t));
        std::printf("pub const PTHREAD_PROCESS_SHARED: i32 = %d;\n", PTHREAD_PROCESS_SHARED);
        std::printf("pub const PTHREAD_MUTEX_ROBUST: i32 = %d;\n", PTHREAD_MUTEX_ROBUST);
        std::printf("pub const EBUSY: i32 = %d;\npub const EDEADLK: i32 = %d;\n", EBUSY, EDEADLK);
        std::printf("pub const EINVAL: i32 = %d;\npub const EPERM: i32 = %d;\n", EINVAL, EPERM);
        std::printf("pub const EOWNERDEAD: i32 = %d;\npub const ENOTRECOVERABLE: i32 = %d;\n", EOWNERDEAD,
                    ENOTRECOVERABLE);
        struct BadAllocProbe : util::bad_alloc {
            void print() const
            {
                const char* self = reinterpret_cast<const char*>(this);
                const util::detail::ExceptionWithBacktraceBase& b = *this;
                const char* base = reinterpret_cast<const char*>(&b);
                std::printf("pub const UtilBadAlloc_SIZE: usize = %zu;\n", sizeof(util::bad_alloc));
                std::printf("pub const UtilBadAlloc_base: usize = %zu;\n", size_t(base - self));
                std::printf("pub const UtilBadAlloc_m_backtrace: usize = %zu;\n",
                            size_t(reinterpret_cast<const char*>(&m_backtrace) - self));
                std::printf("pub const UtilBadAlloc_m_has_materialized_message: usize = %zu;\n",
                            size_t(reinterpret_cast<const char*>(&m_has_materialized_message) - self));
                std::printf("pub const UtilBadAlloc_m_materialized_message: usize = %zu;\n",
                            size_t(reinterpret_cast<const char*>(&m_materialized_message) - self));
                std::printf("pub const Backtrace_SIZE: usize = %zu;\n", sizeof(util::Backtrace));
            }
        };
        BadAllocProbe probe;
        probe.print();
        // Both vptrs of a constructed util::bad_alloc, as byte offsets into its vtable.
        util::bad_alloc ba;
        const char* vt = util_bad_alloc_vtable;
        const char* vp0;
        const char* vp1;
        const util::detail::ExceptionWithBacktraceBase& bb = ba;
        std::memcpy(&vp0, &ba, sizeof(vp0));
        std::memcpy(&vp1, &bb, sizeof(vp1));
        std::printf("pub const UtilBadAlloc_vptr0: usize = %zu;\n", size_t(vp0 - vt));
        std::printf("pub const UtilBadAlloc_vptr1: usize = %zu;\n", size_t(vp1 - vt));
    }
    {
        // util/interprocess_condvar.cpp (no REALM_CONDVAR_EMULATION here): the
        // shared part is a process-shared CondVar, the mutex's a RobustMutex.
        using util::InterprocessCondVar;
        using util::InterprocessMutex;
        SZ(InterprocessCondVar);
        OFF(InterprocessCondVar, m_shared_part);
        OFF(InterprocessMutex, m_shared_part);
        std::printf("pub const ETIMEDOUT: i32 = %d;\n", ETIMEDOUT);
    }
    {
        // mixed.cpp: Mixed(const Obj&) reads the object's key and its table's key;
        // compare/hash/get_index_data switch on these DataType values.
        OFF(Obj, m_key);
        std::printf("pub const ObjKey_null_value: i64 = %lld;\n", (long long)ObjKey().value);
        std::printf("pub const TableKey_null_value: u32 = %u;\n", TableKey::null_value);
        const std::pair<const char*, DataType> types[] = {
            {"Int", type_Int},         {"Bool", type_Bool},         {"String", type_String},
            {"Binary", type_Binary},   {"Mixed", type_Mixed},       {"Timestamp", type_Timestamp},
            {"Float", type_Float},     {"Double", type_Double},     {"Decimal", type_Decimal},
            {"Link", type_Link},       {"ObjectId", type_ObjectId}, {"TypedLink", type_TypedLink},
            {"UUID", type_UUID},       {"TypeOfValue", type_TypeOfValue}, {"Set", type_Set},
        };
        for (auto& [name, t] : types)
            std::printf("pub const DataType_%s: i32 = %d;\n", name, int(t));
    }
    {
        // history.cpp: InRealmHistoryImpl is a Replication whose constructor and
        // destructor are inlined into the unit; InRealmHistory is an _impl::History
        // holding a heap BinaryColumn whose root is parented by Group::m_top.
        SZ(Replication);
        OFF(Replication, m_stream);
        OFF(Replication, m_encoder);
        OFF(Replication, m_logger);
        OFF(Replication, m_selected_table);
        OFF(Replication, m_selected_obj);
        OFF(Replication, m_selected_collection);
        OFF(Replication, m_most_recently_created_object);
        using CollectionId = Replication::CollectionId;
        SZ(CollectionId);
        OFF(CollectionId, table_key);
        OFF(CollectionId, object_key);
        OFF(CollectionId, path);
        using TransactLogBufferStream = _impl::TransactLogBufferStream;
        SZ(TransactLogBufferStream);
        OFF(TransactLogBufferStream, m_buffer);
        using CharBuffer = util::Buffer<char>;
        OFF(CharBuffer, m_data);
        OFF(CharBuffer, m_size);
        using History = _impl::History;
        SZ(History);
        OFF(History, m_group);
        OFF(History, m_updated);
        SZ(BinaryColumn);
        using BTB = BPlusTree<BinaryData>;
        std::printf("pub const BPlusTreeBinary_m_leaf_cache: usize = %zu;\n", offsetof(BTB, m_leaf_cache));
        {
            alignas(BTB::LeafNode) char lbuf[sizeof(BTB::LeafNode)];
            auto* leaf = reinterpret_cast<BTB::LeafNode*>(lbuf);
            ArrayBinary* arr = leaf;
            BPlusTreeNode* node = leaf;
            std::printf("pub const BPlusTreeBinary_LeafNode_NODE_BASE: usize = %zu;\n",
                        size_t(reinterpret_cast<char*>(node) - lbuf));
            std::printf("pub const BPlusTreeBinary_LeafNode_ARRAY_BASE: usize = %zu;\n",
                        size_t(reinterpret_cast<char*>(arr) - lbuf));
        }
        OFF(Group, m_top);
        std::printf("pub const Group_s_hist_type_ndx: usize = %zu;\n", Group::s_hist_type_ndx);
        std::printf("pub const Group_s_hist_ref_ndx: usize = %zu;\n", Group::s_hist_ref_ndx);
        {
            alignas(DB) static char dbuf[sizeof(DB)];
            DB* db = reinterpret_cast<DB*>(dbuf);
            std::printf("pub const DB_m_alloc: usize = %zu;\n",
                        size_t(reinterpret_cast<char*>(&(db->*db_alloc_member(DbAllocTag{}))) - dbuf));
        }
        // db.cpp
        SZ(DB);
        OFF(DB, m_mutex);
        OFF(DB, m_transaction_count);
        OFF(DB, m_history);
        OFF(DB, m_version_manager);
        OFF(DB, m_marker_observer);
        OFF(DB, m_replication);
        OFF(DB, m_free_space);
        OFF(DB, m_locked_space);
        OFF(DB, m_used_space);
        OFF(DB, m_local_locks_held);
        OFF(DB, m_evac_stage);
        OFF(DB, m_file);
        OFF(DB, m_file_map);
        OFF(DB, m_in_memory_info);
        OFF(DB, m_info);
        OFF(DB, m_wait_for_change_enabled);
        OFF(DB, m_write_transaction_open);
        OFF(DB, m_db_path);
        OFF(DB, m_file_format_version);
        OFF(DB, m_writemutex);
        OFF(DB, m_fake_read_lock_if_immutable);
        OFF(DB, m_controlmutex);
        OFF(DB, m_versionlist_mutex);
        OFF(DB, m_new_commit_available);
        OFF(DB, m_pick_next_writer);
        OFF(DB, m_upgrade_callback);
        OFF(DB, m_commit_helper);
        OFF(DB, m_commit_listener_mutex);
        OFF(DB, m_commit_listeners);
        OFF(DB, m_is_sync_agent);
        OFF(DB, m_log_id);
        {
            using RLI = DB::ReadLockInfo;
            SZ(RLI);
            OFF(RLI, m_version);
            OFF(RLI, m_reader_idx);
            OFF(RLI, m_top_ref);
            OFF(RLI, m_file_size);
            OFF(RLI, m_type);
        }
        SZ(DBOptions);
        OFF(DBOptions, durability);
        OFF(DBOptions, encryption_key);
        OFF(DBOptions, allow_file_format_upgrade);
        OFF(DBOptions, upgrade_callback);
        OFF(DBOptions, temp_dir);
        OFF(DBOptions, is_immutable);
        OFF(DBOptions, backup_at_file_format_change);
        OFF(DBOptions, accepted_versions);
        OFF(DBOptions, to_be_deleted);
        OFF(DBOptions, logger);
        OFF(DBOptions, enable_async_writes);
        OFF(DBOptions, no_create);
        OFF(DBOptions, clear_on_invalid_file);
        {
            using IpcMutexShared = util::InterprocessMutex::SharedPart;
            using IpcCondVarShared = util::InterprocessCondVar::SharedPart;
            SZ(IpcMutexShared);
            SZ(IpcCondVarShared);
        }
        SZ(Transaction);
        OFF(Transaction, m_read_lock);
        OFF(Transaction, m_tables_to_clear);
        OFF(Transaction, m_async_mutex);
        OFF(Transaction, m_async_stage);
        OFF(Transaction, m_request_time_point);
        OFF(Transaction, m_waiting_for_write_lock);
        OFF(Transaction, m_async_cv);
        OFF(Transaction, m_log_id);
        OFF(Transaction, m_history);
        OFF(Transaction, m_transact_stage);
        OFF(Transaction, m_history_read);
        OFF(Transaction, m_oldest_version_not_persisted);
        OFF(Transaction, m_commit_exception);
        OFF(Transaction, m_async_commit_has_failed);
        OFF(Transaction, m_waiting_for_sync);
        SZ(BinaryIterator);
        OFF(BinaryIterator, m_end_of_data);
        OFF(BinaryIterator, m_binary_col);
        OFF(BinaryIterator, m_ndx);
        OFF(BinaryIterator, m_pos);
        OFF(BinaryIterator, m_binary);
        std::printf("pub const Replication_hist_InRealm: i32 = %d;\n", int(Replication::hist_InRealm));
        std::printf("pub const Instruction_RenameColumn: i64 = %d;\n", int(_impl::instr_RenameColumn));
        std::printf("pub const Instruction_TypedLinkChange: i64 = %d;\n", int(_impl::instr_TypedLinkChange));
    }
    {
        // backup_restore.cpp: BackupHandler, and the AppendToFileLogger that
        // ensure_logger() builds inline (Logger -> StreamLogger -> File,
        // File::Streambuf, std::ostream).
        SZ(BackupHandler);
        OFF(BackupHandler, m_path);
        OFF(BackupHandler, m_prefix);
        OFF(BackupHandler, m_time_buf);
        std::printf("pub const BackupHandler_m_time_buf_SIZE: usize = %zu;\n", sizeof(BackupHandler::m_time_buf));
        OFF(BackupHandler, m_accepted_versions);
        OFF(BackupHandler, m_delete_versions);
        OFF(BackupHandler, m_logger);
        using util::AppendToFileLogger;
        using util::Logger;
        using util::LogCategory;
        using util::StreamLogger;
        SZ(AppendToFileLogger);
        OFF(Logger, m_threshold_base);
        OFF(Logger, m_level_thresholds);
        OFF(Logger, m_category);
        std::printf("pub const Logger_ThresholdLevels_SIZE: usize = %zu;\n", sizeof(Logger::ThresholdLevels));
        OFF(StreamLogger, m_out);
        OFF(AppendToFileLogger, m_file);
        OFF(AppendToFileLogger, m_streambuf);
        OFF(AppendToFileLogger, m_out);
        using FileStreambuf = util::File::Streambuf;
        SZ(FileStreambuf);
        OFF(FileStreambuf, m_file);
        OFF(FileStreambuf, m_buffer);
        std::printf("pub const StdOstream_SIZE: usize = %zu;\n", sizeof(std::ostream));
        OFF(LogCategory, m_index);
        std::printf("pub const LogLevel_info: i32 = %d;\n", int(Logger::Level::info));
        std::printf("pub const LogLevel_error: i32 = %d;\n", int(Logger::Level::error));
        std::printf("pub const File_mode_Append: i32 = %d;\n", int(util::File::mode_Append));
        std::printf("pub const File_mode_Read: i32 = %d;\n", int(util::File::mode_Read));
        std::printf("pub const UtilFile_SIZE: usize = %zu;\n", sizeof(util::File));
        std::printf("pub const UtilBufferChar_SIZE: usize = %zu;\n", sizeof(util::Buffer<char>));
        std::printf("pub const AppendBufferChar_SIZE: usize = %zu;\n", sizeof(util::AppendBuffer<char>));
        std::printf("pub const AppendBufferChar_m_buffer: usize = %zu;\n", offsetof(util::AppendBuffer<char>, m_buffer));
        std::printf("pub const AppendBufferChar_m_size: usize = %zu;\n", offsetof(util::AppendBuffer<char>, m_size));
        std::printf("pub const UtilBufferChar_m_data: usize = %zu;\n", offsetof(util::Buffer<char>, m_data));
        std::printf("pub const UtilBufferChar_m_size: usize = %zu;\n", offsetof(util::Buffer<char>, m_size));
        std::printf("pub const ErrorCodes_RangeError: i32 = %d;\n", int(ErrorCodes::RangeError));
        std::printf("pub const ChunkedBinaryData_SIZE: usize = %zu;\n", sizeof(ChunkedBinaryData));
        std::printf("pub const StdTm_SIZE: usize = %zu;\n", sizeof(std::tm));
        // util/compression.cpp
        using CMA = util::compression::CompressMemoryArena;
        std::printf("pub const CompressMemoryArena_SIZE: usize = %zu;\n", sizeof(CMA));
        std::printf("pub const CompressMemoryArena_m_size: usize = %zu;\n", offsetof(CMA, m_size));
        std::printf("pub const CompressMemoryArena_m_offset: usize = %zu;\n", offsetof(CMA, m_offset));
        std::printf("pub const CompressMemoryArena_m_buffer: usize = %zu;\n", offsetof(CMA, m_buffer));
        std::printf("pub const SimpleInputStream_SIZE: usize = %zu;\n", sizeof(util::SimpleInputStream));
        std::printf("pub const SimpleInputStream_m_data: usize = %zu;\n", offsetof(util::SimpleInputStream, m_data));
        std::printf("pub const ZStream_SIZE: usize = %zu;\n", sizeof(z_stream));
        std::printf("pub const ZStream_msg: usize = %zu;\n", offsetof(z_stream, msg));
        std::printf("pub const ZStream_opaque: usize = %zu;\n", offsetof(z_stream, opaque));
        std::printf("pub const ZStream_adler: usize = %zu;\n", offsetof(z_stream, adler));
        std::printf("pub const StdVectorChar_SIZE: usize = %zu;\n", sizeof(std::vector<char>));
        std::printf("pub const StdVectorChar_max_size: usize = %zu;\n", std::vector<char>().max_size());
        // util/file.cpp
        {
            using F = util::File;
            std::printf("pub const File_m_fd: usize = %zu;\n", offsetof(F, m_fd));
            std::printf("pub const File_m_have_lock: usize = %zu;\n", offsetof(F, m_have_lock));
            std::printf("pub const File_m_encryption: usize = %zu;\n", offsetof(F, m_encryption));
            std::printf("pub const File_m_path: usize = %zu;\n", offsetof(F, m_path));
            std::printf("pub const File_create_Auto: i32 = %d;\n", int(F::create_Auto));
            std::printf("pub const File_create_Never: i32 = %d;\n", int(F::create_Never));
            std::printf("pub const File_create_Must: i32 = %d;\n", int(F::create_Must));
            std::printf("pub const File_flag_Trunc: i32 = %d;\n", int(F::flag_Trunc));
            std::printf("pub const File_flag_Append: i32 = %d;\n", int(F::flag_Append));
            std::printf("pub const File_mode_Update: i32 = %d;\n", int(F::mode_Update));
            std::printf("pub const File_mode_Write: i32 = %d;\n", int(F::mode_Write));
            using MB = F::MapBase;
            std::printf("pub const MapBase_SIZE: usize = %zu;\n", sizeof(MB));
            std::printf("pub const MapBase_m_addr: usize = %zu;\n", offsetof(MB, m_addr));
            std::printf("pub const MapBase_m_size: usize = %zu;\n", offsetof(MB, m_size));
            std::printf("pub const MapBase_m_reservation_size: usize = %zu;\n", offsetof(MB, m_reservation_size));
            std::printf("pub const MapBase_m_offset: usize = %zu;\n", offsetof(MB, m_offset));
            std::printf("pub const MapBase_m_fd: usize = %zu;\n", offsetof(MB, m_fd));
            std::printf("pub const MapBase_m_access_mode: usize = %zu;\n", offsetof(MB, m_access_mode));
            std::printf("pub const MapBase_m_encrypted_mapping: usize = %zu;\n", offsetof(MB, m_encrypted_mapping));
            std::printf("pub const DirScanner_SIZE: usize = %zu;\n", sizeof(util::DirScanner));
            std::printf("pub const DirScanner_m_dirp: usize = %zu;\n", offsetof(util::DirScanner, m_dirp));
            std::printf("pub const UniqueID_SIZE: usize = %zu;\n", sizeof(F::UniqueID));
            std::printf("pub const OptionalUniqueID_SIZE: usize = %zu;\n", sizeof(std::optional<F::UniqueID>));
            {
                std::optional<F::UniqueID> o;
                std::printf("pub const OptionalUniqueID_engaged: usize = %zu;\n",
                            size_t(reinterpret_cast<char*>(&o) + sizeof(F::UniqueID) - reinterpret_cast<char*>(&o)));
            }
            std::printf("pub const EncryptedFile_SIZE: usize = %zu;\n", sizeof(util::EncryptedFile));
            std::printf("pub const EncryptedFile_cryptor: usize = %zu;\n", offsetof(util::EncryptedFile, cryptor));
            std::printf("pub const EncryptedFile_fd: usize = %zu;\n", offsetof(util::EncryptedFile, fd));
            std::printf("pub const EncryptedFile_mutex: usize = %zu;\n", offsetof(util::EncryptedFile, mutex));
            std::printf("pub const AESCryptor_SIZE: usize = %zu;\n", sizeof(util::AESCryptor));
            std::printf("pub const AESCryptor_m_ctx: usize = %zu;\n", offsetof(util::AESCryptor, m_ctx));
            std::printf("pub const AESCryptor_m_key: usize = %zu;\n", offsetof(util::AESCryptor, m_key));
            std::printf("pub const AESCryptor_m_iv_buffer: usize = %zu;\n", offsetof(util::AESCryptor, m_iv_buffer));
            std::printf("pub const AESCryptor_m_iv_buffer_cache: usize = %zu;\n", offsetof(util::AESCryptor, m_iv_buffer_cache));
            std::printf("pub const AESCryptor_m_iv_blocks_read: usize = %zu;\n", offsetof(util::AESCryptor, m_iv_blocks_read));
            std::printf("pub const AESCryptor_m_rw_buffer: usize = %zu;\n", offsetof(util::AESCryptor, m_rw_buffer));
            std::printf("pub const AESCryptor_m_dst_buffer: usize = %zu;\n", offsetof(util::AESCryptor, m_dst_buffer));
            std::printf("pub const StdVectorBool_SIZE: usize = %zu;\n", sizeof(std::vector<bool>));
            std::printf("pub const EncryptedFileMapping_m_file: usize = %zu;\n", offsetof(util::EncryptedFileMapping, m_file));
            std::printf("pub const EncryptedFileMapping_m_addr: usize = %zu;\n", offsetof(util::EncryptedFileMapping, m_addr));
            std::printf("pub const EncryptedFileMapping_m_first_page: usize = %zu;\n", offsetof(util::EncryptedFileMapping, m_first_page));
            std::printf("pub const EncryptedFileMapping_m_page_state: usize = %zu;\n", offsetof(util::EncryptedFileMapping, m_page_state));
            std::printf("pub const EncryptedFileMapping_m_access: usize = %zu;\n", offsetof(util::EncryptedFileMapping, m_access));
            std::printf("pub const EncryptedFileMapping_m_marker: usize = %zu;\n", offsetof(util::EncryptedFileMapping, m_marker));
            std::printf("pub const DecryptionFailed_SIZE: usize = %zu;\n", sizeof(util::DecryptionFailed));
            std::printf("pub const ErrorCodes_DecryptionFailed: i32 = %d;\n", int(ErrorCodes::DecryptionFailed));
            std::printf("pub const EncryptedFile_mappings: usize = %zu;\n", offsetof(util::EncryptedFile, mappings));
            std::printf("pub const FunctionRef_m_obj: usize = %zu;\n", offsetof(F::ForEachHandler, m_obj));
            std::printf("pub const FunctionRef_m_callback: usize = %zu;\n", offsetof(F::ForEachHandler, m_callback));
            std::printf("pub const StructStat_st_dev: usize = %zu;\n", offsetof(struct stat, st_dev));
            std::printf("pub const StructStat_st_ino: usize = %zu;\n", offsetof(struct stat, st_ino));
            std::printf("pub const StructStat_st_size: usize = %zu;\n", offsetof(struct stat, st_size));
            std::printf("pub const StructStat_st_mtime: usize = %zu;\n", offsetof(struct stat, st_mtim));
            std::printf("pub const S_IFDIR: u32 = %u;\n", unsigned(S_IFDIR));
            std::printf("pub const StructStatvfs_SIZE: usize = %zu;\n", sizeof(struct statvfs));
            std::printf("pub const StructStatvfs_f_bsize: usize = %zu;\n", offsetof(struct statvfs, f_bsize));
            std::printf("pub const StructStatvfs_f_bavail: usize = %zu;\n", offsetof(struct statvfs, f_bavail));
            std::printf("pub const Dirent64_d_name: usize = %zu;\n", offsetof(struct dirent64, d_name));
            std::printf("pub const O_RDONLY: i32 = %d;\n", O_RDONLY);
            std::printf("pub const O_RDWR: i32 = %d;\n", O_RDWR);
            std::printf("pub const O_CREAT: i32 = %d;\n", O_CREAT);
            std::printf("pub const O_EXCL: i32 = %d;\n", O_EXCL);
            std::printf("pub const O_TRUNC: i32 = %d;\n", O_TRUNC);
            std::printf("pub const O_APPEND: i32 = %d;\n", O_APPEND);
            std::printf("pub const LOCK_SH: i32 = %d;\n", LOCK_SH);
            std::printf("pub const LOCK_EX: i32 = %d;\n", LOCK_EX);
            std::printf("pub const LOCK_NB: i32 = %d;\n", LOCK_NB);
            std::printf("pub const LOCK_UN: i32 = %d;\n", LOCK_UN);
            std::printf("pub const F_OK: i32 = %d;\n", F_OK);
            std::printf("pub const EACCES: i32 = %d;\n", EACCES);
            std::printf("pub const EROFS: i32 = %d;\n", EROFS);
            std::printf("pub const ETXTBSY: i32 = %d;\n", ETXTBSY);
            std::printf("pub const ENOENT: i32 = %d;\n", ENOENT);
            std::printf("pub const ENOTDIR: i32 = %d;\n", ENOTDIR);
            std::printf("pub const ENOTEMPTY: i32 = %d;\n", ENOTEMPTY);
            std::printf("pub const ENOSPC: i32 = %d;\n", ENOSPC);
            std::printf("pub const EDQUOT: i32 = %d;\n", EDQUOT);
            std::printf("pub const EWOULDBLOCK: i32 = %d;\n", EWOULDBLOCK);
            std::printf("pub const EOPNOTSUPP: i32 = %d;\n", EOPNOTSUPP);
            std::printf("pub const ErrorCodes_PermissionDenied: i32 = %d;\n", int(ErrorCodes::PermissionDenied));
            std::printf("pub const ErrorCodes_FileOperationFailed: i32 = %d;\n", int(ErrorCodes::FileOperationFailed));
            std::printf("pub const ErrorCodes_FileNotFound: i32 = %d;\n", int(ErrorCodes::FileNotFound));
            std::printf("pub const ErrorCodes_OutOfDiskSpace: i32 = %d;\n", int(ErrorCodes::OutOfDiskSpace));
            std::printf("pub const P_TMPDIR: &str = \"%s\";\n", P_tmpdir);
        }
    }
    {
        // util/time.cpp throws util::invalid_argument
        // (ExceptionWithBacktrace<std::invalid_argument>).
        struct InvalidArgProbe : util::invalid_argument {
            using util::invalid_argument::invalid_argument;
            void print() const
            {
                const char* self = reinterpret_cast<const char*>(this);
                const util::detail::ExceptionWithBacktraceBase& b = *this;
                const char* base = reinterpret_cast<const char*>(&b);
                std::printf("pub const UtilInvalidArg_SIZE: usize = %zu;\n", sizeof(util::invalid_argument));
                std::printf("pub const UtilInvalidArg_base: usize = %zu;\n", size_t(base - self));
                std::printf("pub const UtilInvalidArg_m_backtrace: usize = %zu;\n",
                            size_t(reinterpret_cast<const char*>(&m_backtrace) - self));
                std::printf("pub const UtilInvalidArg_m_has_materialized_message: usize = %zu;\n",
                            size_t(reinterpret_cast<const char*>(&m_has_materialized_message) - self));
                std::printf("pub const UtilInvalidArg_m_materialized_message: usize = %zu;\n",
                            size_t(reinterpret_cast<const char*>(&m_materialized_message) - self));
            }
        };
        InvalidArgProbe probe("x");
        probe.print();
        util::invalid_argument ia("x");
        const char* vt = util_invalid_argument_vtable;
        const char* vp0;
        const char* vp1;
        const util::detail::ExceptionWithBacktraceBase& bb = ia;
        std::memcpy(&vp0, &ia, sizeof(vp0));
        std::memcpy(&vp1, &bb, sizeof(vp1));
        std::printf("pub const UtilInvalidArg_vptr0: usize = %zu;\n", size_t(vp0 - vt));
        std::printf("pub const UtilInvalidArg_vptr1: usize = %zu;\n", size_t(vp1 - vt));
        std::printf("pub const StdLogicError_SIZE: usize = %zu;\n", sizeof(std::logic_error));
    }
    {
        // util/memory_stream.cpp: MemoryInputStreambuf's cursor members.
        std::printf("pub const MemoryInputStreambuf_SIZE: usize = %zu;\n", sizeof(util::MemoryInputStreambuf));
        std::printf("pub const MemoryInputStreambuf_m_begin: usize = %zu;\n", offsetof(util::MemoryInputStreambuf, m_begin));
        std::printf("pub const MemoryInputStreambuf_m_end: usize = %zu;\n", offsetof(util::MemoryInputStreambuf, m_end));
        std::printf("pub const MemoryInputStreambuf_m_curr: usize = %zu;\n", offsetof(util::MemoryInputStreambuf, m_curr));
        std::printf("pub const IosBase_beg: i32 = %d;\npub const IosBase_cur: i32 = %d;\npub const IosBase_end: i32 = %d;\n",
                    int(std::ios_base::beg), int(std::ios_base::cur), int(std::ios_base::end));
        std::printf("pub const IosBase_in: i32 = %d;\n", int(std::ios_base::in));
        std::printf("pub const StdFpos_SIZE: usize = %zu;\n", sizeof(std::streampos));
    }
    {
        // util/fifo_helper.cpp
        std::printf("pub const FileAccessError_SIZE: usize = %zu;\n", sizeof(FileAccessError));
        std::printf("pub const ErrorCodes_FileAlreadyExists: i32 = %d;\n", int(ErrorCodes::FileAlreadyExists));
        std::printf("pub const StructStat_SIZE: usize = %zu;\n", sizeof(struct stat));
        std::printf("pub const StructStat_st_mode: usize = %zu;\n", offsetof(struct stat, st_mode));
        std::printf("pub const S_IFMT: u32 = %u;\npub const S_IFIFO: u32 = %u;\n", unsigned(S_IFMT), unsigned(S_IFIFO));
        std::printf("pub const EEXIST: i32 = %d;\npub const ENOSYS: i32 = %d;\n", EEXIST, ENOSYS);
    }
    {
        // util/terminate.cpp
        std::stringstream ss;
        std::printf("pub const StdStringstream_rdbuf: usize = %zu;\n",
                    size_t(reinterpret_cast<char*>(ss.rdbuf()) - reinterpret_cast<char*>(&ss)));
        std::printf("pub const UtilBacktrace_SIZE: usize = %zu;\n", sizeof(util::Backtrace));
    }
    {
        // util/sha_crypto.cpp throws util::runtime_error
        // (ExceptionWithBacktrace<std::runtime_error>).
        struct RuntimeErrorProbe : util::runtime_error {
            using util::runtime_error::runtime_error;
            void print() const
            {
                const char* self = reinterpret_cast<const char*>(this);
                const util::detail::ExceptionWithBacktraceBase& b = *this;
                std::printf("pub const UtilRuntimeError_SIZE: usize = %zu;\n", sizeof(util::runtime_error));
                std::printf("pub const UtilRuntimeError_base: usize = %zu;\n",
                            size_t(reinterpret_cast<const char*>(&b) - self));
                std::printf("pub const UtilRuntimeError_m_backtrace: usize = %zu;\n",
                            size_t(reinterpret_cast<const char*>(&m_backtrace) - self));
                std::printf("pub const UtilRuntimeError_m_has_materialized_message: usize = %zu;\n",
                            size_t(reinterpret_cast<const char*>(&m_has_materialized_message) - self));
                std::printf("pub const UtilRuntimeError_m_materialized_message: usize = %zu;\n",
                            size_t(reinterpret_cast<const char*>(&m_materialized_message) - self));
            }
        };
        RuntimeErrorProbe probe("x");
        probe.print();
        util::runtime_error re("x");
        const char* vt = util_runtime_error_vtable;
        const char* vp0;
        const char* vp1;
        const util::detail::ExceptionWithBacktraceBase& bb = re;
        std::memcpy(&vp0, &re, sizeof(vp0));
        std::memcpy(&vp1, &bb, sizeof(vp1));
        std::printf("pub const UtilRuntimeError_vptr0: usize = %zu;\n", size_t(vp0 - vt));
        std::printf("pub const UtilRuntimeError_vptr1: usize = %zu;\n", size_t(vp1 - vt));
        std::printf("pub const StdRuntimeError_SIZE: usize = %zu;\n", sizeof(std::runtime_error));
    }
    {
        // global_key.cpp: operator<< inlines setw / right / setfill / hex,
        // and basic_ios::fill's first-use widen(' ').
        struct IosPeek : std::basic_ios<char> {
            void print()
            {
                const char* b = reinterpret_cast<const char*>(static_cast<std::basic_ios<char>*>(this));
                const char* base = reinterpret_cast<const char*>(static_cast<std::ios_base*>(this));
                std::printf("pub const IosBase_M_flags: usize = %zu;\n",
                            size_t(reinterpret_cast<const char*>(&_M_flags) - base));
                std::printf("pub const BasicIos_M_fill: usize = %zu;\n",
                            size_t(reinterpret_cast<const char*>(&_M_fill) - b));
                std::printf("pub const BasicIos_M_fill_init: usize = %zu;\n",
                            size_t(reinterpret_cast<const char*>(&_M_fill_init) - b));
                std::printf("pub const BasicIos_M_ctype: usize = %zu;\n",
                            size_t(reinterpret_cast<const char*>(&_M_ctype) - b));
                std::printf("pub const IosBase_vs_BasicIos: usize = %zu;\n", size_t(base - b));
            }
        };
        IosPeek().print();
        struct CtypePeek : std::ctype<char> {
            CtypePeek()
                : std::ctype<char>(nullptr, false, 1)
            {
            }
            void print()
            {
                const char* b = reinterpret_cast<const char*>(static_cast<std::ctype<char>*>(this));
                std::printf("pub const CtypeChar_M_widen_ok: usize = %zu;\n",
                            size_t(reinterpret_cast<const char*>(&_M_widen_ok) - b));
            }
        };
        CtypePeek().print();
        // do_widen's vtable byte offset: on the Itanium ABI a pointer to a
        // virtual member function holds 1 + that offset.
        struct W : std::ctype<char> {
            static size_t voff()
            {
                char (std::ctype<char>::*p)(char) const = &W::do_widen;
                std::uintptr_t raw;
                std::memcpy(&raw, &p, sizeof raw);
                return size_t(raw - 1);
            }
        };
        std::printf("pub const CtypeChar_do_widen_VOFF: usize = %zu;\n", W::voff());
        std::printf("pub const IosFmt_adjustfield: u32 = %u;\npub const IosFmt_right: u32 = %u;\n",
                    unsigned(std::ios_base::adjustfield), unsigned(std::ios_base::right));
        std::printf("pub const IosFmt_basefield: u32 = %u;\npub const IosFmt_hex: u32 = %u;\n",
                    unsigned(std::ios_base::basefield), unsigned(std::ios_base::hex));
        std::printf("pub const IosFmt_uppercase: u32 = %u;\n", unsigned(std::ios_base::uppercase));
        std::printf("pub const ErrorCodes_BadServerUrl: i32 = %d;\n", int(ErrorCodes::BadServerUrl));
        std::printf("pub const IosState_failbit: i32 = %d;\npub const IosState_badbit: i32 = %d;\n",
                    int(std::ios_base::failbit), int(std::ios_base::badbit));
        std::printf("pub const GlobalKey_SIZE: usize = %zu;\n", sizeof(GlobalKey));
        std::printf("pub const ErrorCodes_InvalidArgument: i32 = %d;\n", int(ErrorCodes::InvalidArgument));
        GlobalKey k(7, 9);
        std::uint64_t w[2];
        std::memcpy(w, &k, 16);
        std::printf("pub const GlobalKey_m_lo: usize = %d;\npub const GlobalKey_m_hi: usize = %d;\n",
                    w[0] == 9 ? 0 : 8, w[0] == 7 ? 0 : 8);
    }
    {
        using namespace realm;
        // tokenizer.cpp: Tokenizer fields, TokenInfo, and the libstdc++
        // vector / _Rb_tree (set<string>, map<string, TokenInfo>) layouts it builds.
        struct TokPeek : Tokenizer {
            bool next() override { return false; }
        };
        TokPeek t;
        auto off = [&](const void* f) { return size_t(static_cast<const char*>(f) - reinterpret_cast<const char*>(&t)); };
        std::printf("pub const Tokenizer_SIZE: usize = %zu;\n", sizeof(Tokenizer));
        std::printf("pub const Tokenizer_m_text: usize = %zu;\n", off(&t.m_text));
        std::printf("pub const Tokenizer_m_start_pos: usize = %zu;\n", off(&t.m_start_pos));
        std::printf("pub const Tokenizer_m_cur_pos: usize = %zu;\n", off(&t.m_cur_pos));
        std::printf("pub const Tokenizer_m_end_pos: usize = %zu;\n", off(&t.m_end_pos));
        std::printf("pub const Tokenizer_m_size: usize = %zu;\n", off(&t.m_size));
        std::printf("pub const Tokenizer_m_start: usize = %zu;\n", off(&t.m_start));
        std::printf("pub const Tokenizer_m_end: usize = %zu;\n", off(&t.m_end));
        std::printf("pub const Tokenizer_m_buffer: usize = %zu;\n", off(&t.m_buffer));
        std::printf("pub const Tokenizer_s_buffer_size: usize = %d;\n", int(Tokenizer::s_buffer_size));
        TokenInfo ti;
        auto toff = [&](const void* f) { return size_t(static_cast<const char*>(f) - reinterpret_cast<const char*>(&ti)); };
        std::printf("pub const TokenInfo_SIZE: usize = %zu;\n", sizeof(TokenInfo));
        std::printf("pub const TokenInfo_weight: usize = %zu;\n", toff(&ti.weight));
        std::printf("pub const TokenInfo_frequency: usize = %zu;\n", toff(&ti.frequency));
        std::printf("pub const TokenInfo_positions: usize = %zu;\n", toff(&ti.positions));
        std::printf("pub const TokenInfo_ranges: usize = %zu;\n", toff(&ti.ranges));
        // libstdc++ keeps these internals protected, and <vector>/<set> are
        // included before the access #define: find the fields by value.
        auto word_at = [](const void* obj, size_t sz, std::uintptr_t want) {
            for (size_t o = 0; o + 8 <= sz; o += 8) {
                std::uintptr_t w;
                std::memcpy(&w, static_cast<const char*>(obj) + o, 8);
                if (w == want)
                    return o;
            }
            return size_t(999);
        };
        std::vector<unsigned> v;
        v.reserve(4);
        v.push_back(1);
        std::printf("pub const StdVector_SIZE: usize = %zu;\n", sizeof v);
        std::printf("pub const StdVector_start: usize = %zu;\n", word_at(&v, sizeof v, std::uintptr_t(v.data())));
        std::printf("pub const StdVector_finish: usize = %zu;\n", word_at(&v, sizeof v, std::uintptr_t(v.data() + 1)));
        std::printf("pub const StdVector_end_of_storage: usize = %zu;\n",
                    word_at(&v, sizeof v, std::uintptr_t(v.data() + 4)));
        std::set<std::string> st;
        size_t hdr = 999;
        for (size_t o = 0; o + 32 <= sizeof st; o += 8) {
            std::uintptr_t l, r;
            std::memcpy(&l, reinterpret_cast<const char*>(&st) + o + 16, 8);
            std::memcpy(&r, reinterpret_cast<const char*>(&st) + o + 24, 8);
            if (l == std::uintptr_t(&st) + o && r == l) {
                hdr = o;
                break;
            }
        }
        st.insert("x");
        std::printf("pub const StdSet_SIZE: usize = %zu;\n", sizeof st);
        std::printf("pub const StdMap_SIZE: usize = %zu;\n", sizeof(TokenInfoMap));
        std::printf("pub const RbTree_header: usize = %zu;\n", hdr);
        std::printf("pub const RbTree_node_count: usize = %zu;\n",
                    hdr + 32 + word_at(reinterpret_cast<const char*>(&st) + hdr + 32, sizeof st - hdr - 32, 1));
        std::_Rb_tree_node_base nb;
        auto noff = [&](const void* f) { return size_t(static_cast<const char*>(f) - reinterpret_cast<const char*>(&nb)); };
        std::printf("pub const RbNode_color: usize = %zu;\n", noff(&nb._M_color));
        std::printf("pub const RbNode_parent: usize = %zu;\n", noff(&nb._M_parent));
        std::printf("pub const RbNode_left: usize = %zu;\n", noff(&nb._M_left));
        std::printf("pub const RbNode_right: usize = %zu;\n", noff(&nb._M_right));
        std::printf("pub const RbNode_red: i32 = %d;\n", int(std::_S_red));
        std::printf("pub const RbNodeString_SIZE: usize = %zu;\n", sizeof(std::_Rb_tree_node<std::string>));
        std::printf("pub const RbNode_value: usize = %zu;\n", sizeof(std::_Rb_tree_node_base));
        using MapNode = std::_Rb_tree_node<TokenInfoMap::value_type>;
        std::printf("pub const RbNodeTokenInfo_SIZE: usize = %zu;\n", sizeof(MapNode));
        std::printf("pub const PairStringTokenInfo_second: usize = %zu;\n",
                    offsetof(TokenInfoMap::value_type, second));
        std::printf("pub const StdPairSets_second: usize = %zu;\n",
                    offsetof(decltype(std::declval<Tokenizer&>().get_search_tokens()), second));
        // util/enum.cpp: EnumMapper's two maps and their node types.
        using EM = realm::_impl::EnumMapper;
        using IntStr = std::map<int, std::string>::value_type;
        using StrInt = std::map<std::string, int>::value_type;
        using IntStrNode = std::_Rb_tree_node<IntStr>;
        using StrIntNode = std::_Rb_tree_node<StrInt>;
        std::printf("pub const EnumMapper_SIZE: usize = %zu;\n", sizeof(EM));
        std::printf("pub const EnumMapper_value_to_name: usize = %zu;\n", offsetof(EM, value_to_name));
        std::printf("pub const EnumMapper_name_to_value: usize = %zu;\n", offsetof(EM, name_to_value));
        std::printf("pub const RbNodeIntString_SIZE: usize = %zu;\n", sizeof(IntStrNode));
        std::printf("pub const PairIntString_second: usize = %zu;\n",
                    offsetof(IntStr, second));
        std::printf("pub const RbNodeStringInt_SIZE: usize = %zu;\n", sizeof(StrIntNode));
        std::printf("pub const PairStringInt_second: usize = %zu;\n",
                    offsetof(StrInt, second));
        // util/timestamp_formatter.cpp: the formatter and its in-place
        // MemoryOutputStream (ostream vptr, streambuf member, virtual basic_ios).
        std::printf("pub const TimestampFormatter_SIZE: usize = %zu;\n", sizeof(realm::util::TimestampFormatter));
        std::printf("pub const MemoryOutputStream_SIZE: usize = %zu;\n", sizeof(realm::util::MemoryOutputStream));
        std::printf("pub const MemoryOutputStreambuf_SIZE: usize = %zu;\n",
                    sizeof(realm::util::MemoryOutputStreambuf));
        std::printf("pub const StdBasicIos_SIZE: usize = %zu;\n", sizeof(std::basic_ios<char>));
        std::printf("pub const StdIosBase_SIZE: usize = %zu;\n", sizeof(std::ios_base));
        std::printf("pub const TimestampFormatterConfig_SIZE: usize = %zu;\n",
                    sizeof(realm::util::TimestampFormatter::Config));
        // util/uri.cpp: Uri (five strings) and StatusWith<Uri>.
        using realm::util::Uri;
        using SWUri = realm::StatusWith<Uri>;
        std::printf("pub const Uri_SIZE: usize = %zu;\n", sizeof(Uri));
        std::printf("pub const Uri_m_scheme: usize = %zu;\n", offsetof(Uri, m_scheme));
        std::printf("pub const Uri_m_auth: usize = %zu;\n", offsetof(Uri, m_auth));
        std::printf("pub const Uri_m_path: usize = %zu;\n", offsetof(Uri, m_path));
        std::printf("pub const Uri_m_query: usize = %zu;\n", offsetof(Uri, m_query));
        std::printf("pub const Uri_m_frag: usize = %zu;\n", offsetof(Uri, m_frag));
        std::printf("pub const StatusWithUri_SIZE: usize = %zu;\n", sizeof(SWUri));
        std::printf("pub const StatusWithUri_m_status: usize = %zu;\n", offsetof(SWUri, m_status));
        std::printf("pub const StatusWithUri_m_value: usize = %zu;\n", offsetof(SWUri, m_value));
        {
            // std::optional<Uri>: payload at +0, engaged flag after it.
            using OptUri = std::optional<Uri>;
            static_assert(std::is_same_v<realm::util::Optional<Uri>, OptUri>);
            alignas(OptUri) static unsigned char obuf[sizeof(OptUri)];
            std::memset(obuf, 0, sizeof obuf);
            auto* opt = new (obuf) OptUri(Uri{});
            size_t engaged = sizeof(OptUri);
            for (size_t i = sizeof(Uri); i < sizeof(OptUri); ++i)
                if (obuf[i] == 1) { engaged = i; break; }
            std::printf("pub const OptionalUri_SIZE: usize = %zu;\n", sizeof(OptUri));
            std::printf("pub const OptionalUri_payload: usize = %zu;\n",
                        size_t(reinterpret_cast<unsigned char*>(&**opt) - obuf));
            std::printf("pub const OptionalUri_engaged: usize = %zu;\n", engaged);
            opt->~OptUri();
        }
    }
    {
        using namespace realm;
        // exceptions.cpp: field offsets of the exception classes it defines.
        UnsupportedFileFormatVersion u(7);
        OutOfBounds ob("x", 1, 2);
        FileAccessError fa(ErrorCodes::FileNotFound, "m", "p", 3);
        auto o = [](const void* base, const void* f) {
            return size_t(static_cast<const char*>(f) - static_cast<const char*>(base));
        };
        std::printf("pub const Exception_m_status: usize = %zu;\n", o(&u, &u.m_status));
        std::printf("pub const UnsupportedFileFormatVersion_SIZE: usize = %zu;\n", sizeof u);
        std::printf("pub const UnsupportedFileFormatVersion_source_version: usize = %zu;\n", o(&u, &u.source_version));
        std::printf("pub const OutOfBounds_SIZE: usize = %zu;\n", sizeof ob);
        std::printf("pub const OutOfBounds_index: usize = %zu;\n", o(&ob, &ob.index));
        std::printf("pub const OutOfBounds_size: usize = %zu;\n", o(&ob, &ob.size));
        std::printf("pub const FileAccessError_m_path: usize = %zu;\n", o(&fa, &fa.m_path));
        std::printf("pub const FileAccessError_m_errno: usize = %zu;\n", o(&fa, &fa.m_errno));
        std::printf("pub const ErrorCodes_UnknownError: i32 = %d;\n", int(ErrorCodes::UnknownError));
        std::printf("pub const ErrorCodes_OutOfBounds: i32 = %d;\n", int(ErrorCodes::OutOfBounds));
        std::printf("pub const ErrorCodes_UnsupportedFileFormatVersion: i32 = %d;\n",
                    int(ErrorCodes::UnsupportedFileFormatVersion));
        std::printf("pub const ErrorCategory_SIZE: usize = %zu;\n", sizeof(ErrorCategory));
    }
    {
        // util/to_string.cpp: the string member of a std::stringbuf (found by
        // value: libstdc++'s members are private), for disposing it with the
        // sized delete that the inlined stream destructors use.
        struct Pb : std::stringbuf {
            static char* pbase_of(std::stringbuf* b)
            {
                return static_cast<Pb*>(b)->pbase();
            }
        };
        std::ostringstream os;
        os << std::string(100, 'x');
        const char* data = Pb::pbase_of(os.rdbuf());
        auto sb = reinterpret_cast<const char*>(os.rdbuf());
        size_t off = 0;
        for (size_t i = sizeof(std::streambuf); i + 8 <= sizeof(std::stringbuf); i += 8) {
            const char* w;
            std::memcpy(&w, sb + i, 8);
            if (w == data && w != nullptr) {
                off = i;
                break;
            }
        }
        std::printf("pub const StdStringbuf_M_string: usize = %zu;\n", off);
        std::printf("pub const StdOstringstream_rdbuf: usize = %zu;\n",
                    size_t(sb - reinterpret_cast<const char*>(&os)));
    }
    {
        // replication.cpp: the selection state, the inline Table/CollectionBase
        // accessors it uses (get_column_name, is_embedded, get_owner_key,
        // get_table), the virtual slots it calls, and the encoder instructions.
        auto slot = [](auto pmf) {
            std::uintptr_t words[2];
            std::memcpy(words, &pmf, sizeof(words));
            return size_t(words[0] - 1);
        };
        OFF(Replication, m_selected_obj_is_newly_created);
        OFF(ClusterTree, m_root);
        OFF(Table, m_spec);
        OFF(Table, m_leaf_ndx2spec_ndx);
        OFF(Table, m_table_type);
        std::printf("pub const Table_Type_Embedded: u8 = %d;\n", int(Table::Type::Embedded));
        std::printf("pub const CollectionBase_get_obj_VSLOT: usize = %zu;\n", slot(&CollectionBase::get_obj));
        std::printf("pub const CollectionBase_get_col_key_VSLOT: usize = %zu;\n", slot(&CollectionBase::get_col_key));
        std::printf("pub const CollectionBase_get_stable_path_VSLOT: usize = %zu;\n",
                    slot(&CollectionBase::get_stable_path));
        std::printf("pub const CollectionBase_get_short_path_VSLOT: usize = %zu;\n",
                    slot(&CollectionBase::get_short_path));
        std::printf("pub const CollectionBase_get_collection_type_VSLOT: usize = %zu;\n",
                    slot(&CollectionBase::get_collection_type));
        std::printf("pub const CollectionBase_translate_index_VSLOT: usize = %zu;\n",
                    slot(&CollectionBase::translate_index));
        std::printf("pub const CollectionBase_size_VSLOT: usize = %zu;\n", slot(&CollectionBase::size));
        {
            alignas(Lst<ObjKey>) static char lbuf[sizeof(Lst<ObjKey>)];
            auto* lst = reinterpret_cast<Lst<ObjKey>*>(lbuf);
            const CollectionBase* cb = lst;
            std::printf("pub const LstObjKey_COLLECTION_BASE: usize = %zu;\n",
                        size_t(reinterpret_cast<const char*>(cb) - lbuf));
        }
        {
            void (util::Logger::*f)(const util::LogCategory&, util::Logger::Level, const std::string&) =
                &util::Logger::do_log;
            std::printf("pub const Logger_do_log_VSLOT: usize = %zu;\n", slot(f));
        }
        std::printf("pub const Logger_Level_trace: i32 = %d;\n", int(util::Logger::Level::trace));
        std::printf("pub const Logger_Level_debug: i32 = %d;\n", int(util::Logger::Level::debug));
        std::printf("pub const Logger_max_width_of_value: usize = %zu;\n", size_t(util::Logger::max_width_of_value));
        SZ(PathElement);
        OFF(PathElement, int_val);
        OFF(PathElement, string_val);
        OFF(PathElement, m_type);
        std::printf("pub const PathElement_Type_column: i32 = %d;\n", int(PathElement::Type::column));
        std::printf("pub const PathElement_Type_key: i32 = %d;\n", int(PathElement::Type::key));
        OFF(StableIndex, m_is_column);
        OFF(StableIndex, m_col_index);
        std::printf("pub const ColAttr_List: u32 = %d;\n", int(col_attr_List));
        std::printf("pub const ColAttr_Dictionary: u32 = %d;\n", int(col_attr_Dictionary));
        std::printf("pub const ColAttr_Set: u32 = %d;\n", int(col_attr_Set));
        std::printf("pub const ColAttr_Collection: u32 = %d;\n", int(col_attr_Collection));
        std::printf("pub const ColType_Link: u32 = %d;\n", int(col_type_Link));
        std::printf("pub const Mixed_TYPE_LINK: u32 = %d;\n", int(type_Link) + 1);
        std::printf("pub const ObjKey_SIZE: usize = %zu;\n", sizeof(ObjKey));
        using namespace _impl;
        std::printf("pub const Instruction_InsertGroupLevelTable: i64 = %d;\n", int(instr_InsertGroupLevelTable));
        std::printf("pub const Instruction_EraseGroupLevelTable: i64 = %d;\n", int(instr_EraseGroupLevelTable));
        std::printf("pub const Instruction_RenameGroupLevelTable: i64 = %d;\n", int(instr_RenameGroupLevelTable));
        std::printf("pub const Instruction_CreateObject: i64 = %d;\n", int(instr_CreateObject));
        std::printf("pub const Instruction_RemoveObject: i64 = %d;\n", int(instr_RemoveObject));
        std::printf("pub const Instruction_Set: i64 = %d;\n", int(instr_Set));
        std::printf("pub const Instruction_SetDefault: i64 = %d;\n", int(instr_SetDefault));
        std::printf("pub const Instruction_InsertColumn: i64 = %d;\n", int(instr_InsertColumn));
        std::printf("pub const Instruction_EraseColumn: i64 = %d;\n", int(instr_EraseColumn));
        std::printf("pub const Instruction_CollectionInsert: i64 = %d;\n", int(instr_CollectionInsert));
        std::printf("pub const Instruction_CollectionSet: i64 = %d;\n", int(instr_CollectionSet));
        std::printf("pub const Instruction_CollectionMove: i64 = %d;\n", int(instr_CollectionMove));
        std::printf("pub const Instruction_CollectionErase: i64 = %d;\n", int(instr_CollectionErase));
        std::printf("pub const Instruction_CollectionClear: i64 = %d;\n", int(instr_CollectionClear));
        std::printf("pub const Replication_hist_None: i32 = %d;\n", int(Replication::hist_None));
        std::printf("pub const Replication_hist_OutOfRealm: i32 = %d;\n", int(Replication::hist_OutOfRealm));
        std::printf("pub const Replication_hist_SyncClient: i32 = %d;\n", int(Replication::hist_SyncClient));
        std::printf("pub const Replication_hist_SyncServer: i32 = %d;\n", int(Replication::hist_SyncServer));
    }
    {
        // util/serializer.cpp
        using util::serializer::SerialisationState;
        SZ(SerialisationState);
        OFF(SerialisationState, subquery_prefix_list);
        OFF(SerialisationState, group);
        OFF(SerialisationState, target_table);
        OFF(Group, m_attached);
        OFF(LinkMap, m_link_column_keys);
        OFF(LinkMap, m_tables);
        OFF(Table, m_spec_ndx2leaf_ndx);
        OFF(Table, m_top);
        OFF(Table, m_index_refs);
        OFF(Table, m_opposite_table);
        OFF(Table, m_opposite_column);
        OFF(Table, m_index_accessors);
        OFF(Table, m_primary_key_col);
        OFF(Table, m_has_any_embedded_objects);
        OFF(Table, m_in_file_version_at_transaction_boundary);
        SZ(WrappedAllocator);
        OFF(Table, m_leaf_ndx2colkey);
        std::printf("pub const ConstTableRef_SIZE: usize = %zu;\n", sizeof(ConstTableRef));
        std::printf("pub const ColType_BackLink: u32 = %d;\n", int(col_type_BackLink));
        std::printf("pub const ExpressionComparisonType_Any: u8 = %d;\n", int(ExpressionComparisonType::Any));
        std::printf("pub const ExpressionComparisonType_All: u8 = %d;\n", int(ExpressionComparisonType::All));
        std::printf("pub const ExpressionComparisonType_None: u8 = %d;\n", int(ExpressionComparisonType::None));
        std::printf("pub const OptionalExpressionComparisonType_SIZE: usize = %zu;\n",
                    sizeof(std::optional<ExpressionComparisonType>));
        std::stringstream ss;
        std::ios_base& ios = ss;
        ios.precision(12345);
        size_t po = size_t(-1);
        for (size_t off = 0; off + 8 <= sizeof(std::ios_base); off += 8) {
            long w;
            std::memcpy(&w, reinterpret_cast<char*>(&ios) + off, 8);
            if (w == 12345)
                po = off;
        }
        std::printf("pub const IosBase_M_precision: usize = %zu;\n", po);
        using BacklinkOrigin = Table::BacklinkOrigin;
        SZ(BacklinkOrigin);
        BacklinkOrigin bo{std::pair<ConstTableRef, ColKey>{ConstTableRef(), ColKey(77)}};
        size_t co = size_t(-1);
        for (size_t off = 0; off + 8 <= sizeof(bo); off += 8) {
            long w;
            std::memcpy(&w, reinterpret_cast<char*>(&bo) + off, 8);
            if (w == 77)
                co = off;
        }
        std::printf("pub const BacklinkOrigin_second: usize = %zu;\n", co);
        std::printf("pub const BacklinkOrigin_engaged: usize = %zu;\n", sizeof(bo) - 8);
    }
    {
        // impl/copy_replication.cpp. Its members are private and the header
        // reaches db.hpp, so the offsets are found in a constructed object: m_tr
        // holds a sentinel pointer, and an empty std::map's header points to
        // itself (_M_left = &header).
        using _impl::CopyReplication;
        auto slot = [](auto pmf) {
            std::uintptr_t words[2];
            std::memcpy(words, &pmf, sizeof(words));
            return size_t(words[0] - 1);
        };
        SZ(CopyReplication);
        alignas(CopyReplication) static unsigned char cbuf[sizeof(CopyReplication)];
        auto sentinel = reinterpret_cast<Transaction*>(std::uintptr_t(0x5a5a5a5a5a5a5a50));
        auto* cr = new (cbuf) CopyReplication(TransactionRef(sentinel, [](Transaction*) {}));
        size_t tr_off = size_t(-1), map_off = size_t(-1);
        for (size_t off = 0; off + 8 <= sizeof(cbuf); off += 8) {
            std::uintptr_t w;
            std::memcpy(&w, cbuf + off, 8);
            if (w == std::uintptr_t(sentinel) && tr_off == size_t(-1))
                tr_off = off;
            if (off >= 24 && w == std::uintptr_t(cbuf + off - 16) && map_off == size_t(-1))
                map_off = off - 24;
        }
        cr->~CopyReplication();
        std::printf("pub const CopyReplication_m_tr: usize = %zu;\n", tr_off);
        std::printf("pub const CopyReplication_m_table_map: usize = %zu;\n", map_off);
        SZ(LnkLst);
        SZ(Dictionary);
        SZ(FieldValues);
        using DictionaryInsertResult = std::pair<Dictionary::Iterator, bool>;
        SZ(DictionaryInsertResult);
        std::printf("pub const LstBase_clear_VSLOT: usize = %zu;\n", slot(&LstBase::clear));
        void (LstBase::*lia)(size_t, Mixed) = &LstBase::insert_any;
        std::printf("pub const LstBase_insert_any_VSLOT: usize = %zu;\n", slot(lia));
        std::pair<size_t, bool> (SetBase::*sia)(Mixed) = &SetBase::insert_any;
        std::printf("pub const SetBase_insert_any_VSLOT: usize = %zu;\n", slot(sia));
        OFF(Group, m_table_names);
        {
            // group_writer.cpp (unit 83)
            SZ(GroupWriter);
            OFF(GroupWriter, m_group);
            OFF(GroupWriter, m_alloc);
            OFF(GroupWriter, m_durability);
            OFF(GroupWriter, m_window_mgr);
            OFF(GroupWriter, m_free_positions);
            OFF(GroupWriter, m_free_lengths);
            OFF(GroupWriter, m_free_versions);
            OFF(GroupWriter, m_current_version);
            OFF(GroupWriter, m_oldest_reachable_version);
            OFF(GroupWriter, m_top_ref_map);
            OFF(GroupWriter, m_any_new_unreachables);
            OFF(GroupWriter, m_free_space_size);
            OFF(GroupWriter, m_locked_space_size);
            OFF(GroupWriter, m_evacuation_limit);
            OFF(GroupWriter, m_backoff);
            OFF(GroupWriter, m_logical_size);
            OFF(GroupWriter, m_not_free_in_file);
            OFF(GroupWriter, m_under_evacuation);
            OFF(GroupWriter, m_size_map);
            OFF(GroupWriter, m_evacuation_progress);
            std::printf("pub const GroupWriter_FreeSpaceEntry_SIZE: usize = %zu;\n", sizeof(GroupWriter::FreeSpaceEntry));
            std::printf("pub const GroupWriter_FreeSpaceEntry_ref: usize = %zu;\n", offsetof(GroupWriter::FreeSpaceEntry, ref));
            std::printf("pub const GroupWriter_FreeSpaceEntry_size: usize = %zu;\n", offsetof(GroupWriter::FreeSpaceEntry, size));
            std::printf("pub const GroupWriter_FreeSpaceEntry_released_at_version: usize = %zu;\n",
                        offsetof(GroupWriter::FreeSpaceEntry, released_at_version));
            SZ(WriteWindowMgr);
            OFF(WriteWindowMgr, m_alloc);
            OFF(WriteWindowMgr, m_durability);
            OFF(WriteWindowMgr, m_map_windows);
            OFF(WriteWindowMgr, m_window_alignment);
            OFF(WriteWindowMgr, m_write_marker);
            std::printf("pub const WriteWindowMgr_num_map_windows: usize = %d;\n", WriteWindowMgr::num_map_windows);
            SZ(GroupCommitter);
            OFF(GroupCommitter, m_group);
            OFF(GroupCommitter, m_alloc);
            OFF(GroupCommitter, m_durability);
            OFF(GroupCommitter, m_window_mgr);
            SZ(VersionInfo);
            OFF(VersionInfo, top_ref);
            OFF(VersionInfo, logical_file_size);
            OFF(VersionInfo, reachable_blocks);
            std::printf("pub const RbNodeVersionInfo_SIZE: usize = %zu;\n",
                        sizeof(std::_Rb_tree_node<std::pair<const uint64_t, VersionInfo>>));
            std::printf("pub const RbNodePairSizeT_SIZE: usize = %zu;\n",
                        sizeof(std::_Rb_tree_node<std::pair<const size_t, size_t>>));
            std::printf("pub const FileMapChar_SIZE: usize = %zu;\n", sizeof(util::File::Map<char>));
            std::printf("pub const Durability_Full: i32 = %d;\n", int(DBOptions::Durability::Full));
            std::printf("pub const Durability_MemOnly: i32 = %d;\n", int(DBOptions::Durability::MemOnly));
            std::printf("pub const Durability_Unsafe: i32 = %d;\n", int(DBOptions::Durability::Unsafe));
            OFF(Group, m_alloc);
            OFF(Group, m_tables);
            std::printf("pub const Group_s_table_name_ndx: usize = %zu;\n", Group::s_table_name_ndx);
            std::printf("pub const Group_s_table_refs_ndx: usize = %zu;\n", Group::s_table_refs_ndx);
            std::printf("pub const Group_s_file_size_ndx: usize = %zu;\n", Group::s_file_size_ndx);
            std::printf("pub const Group_s_free_pos_ndx: usize = %zu;\n", Group::s_free_pos_ndx);
            std::printf("pub const Group_s_free_size_ndx: usize = %zu;\n", Group::s_free_size_ndx);
            std::printf("pub const Group_s_free_version_ndx: usize = %zu;\n", Group::s_free_version_ndx);
            std::printf("pub const Group_s_version_ndx: usize = %zu;\n", Group::s_version_ndx);
            std::printf("pub const Group_s_evacuation_point_ndx: usize = %zu;\n", Group::s_evacuation_point_ndx);
            OFF(SlabAlloc, m_attach_mode);
            OFF(SlabAlloc, m_file);
            OFF(SlabAlloc, m_virtual_file_size);
            std::printf("pub const SlabAlloc_attach_Heap: i32 = %d;\n", int(SlabAlloc::attach_Heap));
            std::printf("pub const SlabAlloc_attach_SharedFile: i32 = %d;\n", int(SlabAlloc::attach_SharedFile));
            std::printf("pub const SlabAlloc_flags_SelectBit: u8 = %d;\n", int(SlabAlloc::flags_SelectBit));
            std::printf("pub const SlabAlloc_Header_SIZE: usize = %zu;\n", sizeof(SlabAlloc::Header));
            std::printf("pub const SlabAlloc_Header_m_top_ref: usize = %zu;\n", offsetof(SlabAlloc::Header, m_top_ref));
            std::printf("pub const SlabAlloc_Header_m_file_format: usize = %zu;\n",
                        offsetof(SlabAlloc::Header, m_file_format));
            std::printf("pub const SlabAlloc_Header_m_flags: usize = %zu;\n", offsetof(SlabAlloc::Header, m_flags));
            // unit 84: alloc_slab.cpp
            SZ(SlabAlloc);
            OFF(SlabAlloc, m_cfg);
            OFF(SlabAlloc, m_block_map);
            OFF(SlabAlloc, m_mappings);
            OFF(SlabAlloc, m_translation_table_size);
            OFF(SlabAlloc, m_mapping_version);
            OFF(SlabAlloc, m_youngest_live_version);
            OFF(SlabAlloc, m_mapping_mutex);
            OFF(SlabAlloc, m_old_mappings);
            OFF(SlabAlloc, m_old_translations);
            OFF(SlabAlloc, m_data);
            OFF(SlabAlloc, m_initial_section_size);
            OFF(SlabAlloc, m_section_shifts);
            OFF(SlabAlloc, m_free_space_state);
            OFF(SlabAlloc, m_slabs);
            OFF(SlabAlloc, m_virtual_file_buffer);
            OFF(SlabAlloc, m_free_read_only);
            OFF(SlabAlloc, m_write_observer);
            OFF(SlabAlloc, m_commit_size);
            OFF(SlabAlloc, m_debug_out);
            std::printf("pub const SlabAlloc_attach_None: i32 = %d;\n", int(SlabAlloc::attach_None));
            std::printf("pub const SlabAlloc_attach_OwnedBuffer: i32 = %d;\n", int(SlabAlloc::attach_OwnedBuffer));
            std::printf("pub const SlabAlloc_attach_UsersBuffer: i32 = %d;\n", int(SlabAlloc::attach_UsersBuffer));
            std::printf("pub const SlabAlloc_attach_UnsharedFile: i32 = %d;\n", int(SlabAlloc::attach_UnsharedFile));
            std::printf("pub const SlabAlloc_free_space_Clean: i32 = %d;\n", int(SlabAlloc::free_space_Clean));
            std::printf("pub const SlabAlloc_free_space_Dirty: i32 = %d;\n", int(SlabAlloc::free_space_Dirty));
            std::printf("pub const SlabAlloc_free_space_Invalid: i32 = %d;\n", int(SlabAlloc::free_space_Invalid));
            std::printf("pub const SlabAlloc_minimal_alloc: usize = %d;\n", int(SlabAlloc::minimal_alloc));
            std::printf("pub const SlabAlloc_maximal_alloc: usize = %d;\n", int(SlabAlloc::maximal_alloc));
            std::printf("pub const SlabAlloc_Config_SIZE: usize = %zu;\n", sizeof(SlabAlloc::Config));
            std::printf("pub const SlabAlloc_Config_encryption_key: usize = %zu;\n", offsetof(SlabAlloc::Config, encryption_key));
            std::printf("pub const SlabAlloc_Config_is_shared: usize = %zu;\n", offsetof(SlabAlloc::Config, is_shared));
            std::printf("pub const SlabAlloc_Config_read_only: usize = %zu;\n", offsetof(SlabAlloc::Config, read_only));
            std::printf("pub const SlabAlloc_Config_no_create: usize = %zu;\n", offsetof(SlabAlloc::Config, no_create));
            std::printf("pub const SlabAlloc_Config_skip_validate: usize = %zu;\n", offsetof(SlabAlloc::Config, skip_validate));
            std::printf("pub const SlabAlloc_Config_session_initiator: usize = %zu;\n", offsetof(SlabAlloc::Config, session_initiator));
            std::printf("pub const SlabAlloc_Config_clear_file: usize = %zu;\n", offsetof(SlabAlloc::Config, clear_file));
            std::printf("pub const SlabAlloc_Config_clear_file_on_error: usize = %zu;\n", offsetof(SlabAlloc::Config, clear_file_on_error));
            std::printf("pub const SlabAlloc_Config_disable_sync: usize = %zu;\n", offsetof(SlabAlloc::Config, disable_sync));
            std::printf("pub const SlabAlloc_Slab_SIZE: usize = %zu;\n", sizeof(SlabAlloc::Slab));
            std::printf("pub const SlabAlloc_Slab_ref_end: usize = %zu;\n", offsetof(SlabAlloc::Slab, ref_end));
            std::printf("pub const SlabAlloc_Slab_addr: usize = %zu;\n", offsetof(SlabAlloc::Slab, addr));
            std::printf("pub const SlabAlloc_Slab_size: usize = %zu;\n", offsetof(SlabAlloc::Slab, size));
            std::printf("pub const SlabAlloc_MemBuffer_SIZE: usize = %zu;\n", sizeof(SlabAlloc::MemBuffer));
            std::printf("pub const SlabAlloc_MemBuffer_addr: usize = %zu;\n", offsetof(SlabAlloc::MemBuffer, addr));
            std::printf("pub const SlabAlloc_MemBuffer_size: usize = %zu;\n", offsetof(SlabAlloc::MemBuffer, size));
            std::printf("pub const SlabAlloc_MemBuffer_start_ref: usize = %zu;\n", offsetof(SlabAlloc::MemBuffer, start_ref));
            std::printf("pub const SlabAlloc_FreeBlock_SIZE: usize = %zu;\n", sizeof(SlabAlloc::FreeBlock));
            std::printf("pub const SlabAlloc_BetweenBlocks_SIZE: usize = %zu;\n", sizeof(SlabAlloc::BetweenBlocks));
            std::printf("pub const SlabAlloc_MapEntry_SIZE: usize = %zu;\n", sizeof(SlabAlloc::MapEntry));
            std::printf("pub const SlabAlloc_MapEntry_primary_mapping: usize = %zu;\n", offsetof(SlabAlloc::MapEntry, primary_mapping));
            std::printf("pub const SlabAlloc_MapEntry_lowest_possible_xover_offset: usize = %zu;\n", offsetof(SlabAlloc::MapEntry, lowest_possible_xover_offset));
            std::printf("pub const SlabAlloc_MapEntry_xover_mapping: usize = %zu;\n", offsetof(SlabAlloc::MapEntry, xover_mapping));
            std::printf("pub const SlabAlloc_OldMapping_SIZE: usize = %zu;\n", sizeof(SlabAlloc::OldMapping));
            std::printf("pub const SlabAlloc_OldMapping_mapping: usize = %zu;\n", offsetof(SlabAlloc::OldMapping, mapping));
            std::printf("pub const SlabAlloc_OldRefTranslation_SIZE: usize = %zu;\n", sizeof(SlabAlloc::OldRefTranslation));
            std::printf("pub const SlabAlloc_OldRefTranslation_translation_count: usize = %zu;\n", offsetof(SlabAlloc::OldRefTranslation, translation_count));
            std::printf("pub const SlabAlloc_OldRefTranslation_translations: usize = %zu;\n", offsetof(SlabAlloc::OldRefTranslation, translations));
            std::printf("pub const SlabAlloc_StreamingFooter_SIZE: usize = %zu;\n", sizeof(SlabAlloc::StreamingFooter));
            std::printf("pub const SlabAlloc_footer_magic_cookie: u64 = %llu;\n", (unsigned long long)SlabAlloc::footer_magic_cookie);
            std::printf("pub const RbNodeIntPtr_SIZE: usize = %zu;\n",
                        sizeof(std::_Rb_tree_node<std::pair<const int, SlabAlloc::FreeBlock*>>));
            std::printf("pub const InvalidDatabase_SIZE: usize = %zu;\n", sizeof(InvalidDatabase));
            std::printf("pub const DB_m_logger: usize = %zu;\n", member_offset(db_logger_member(DbLoggerTag{})));
            std::printf("pub const Transaction_db: usize = %zu;\n", member_offset(tr_db_member(TrDbTag{})));
            std::printf("pub const Logger_Level_detail: i32 = %d;\n", int(util::Logger::Level::detail));
            // unit 85: group.cpp
            SZ(Group);
            OFF(Group, m_local_alloc);
            OFF(Group, m_file_format_version);
            OFF(Group, m_last_seen_mapping_version);
            OFF(Group, m_table_accessors);
            OFF(Group, m_accessor_mutex);
            OFF(Group, m_num_tables);
            OFF(Group, m_is_writable);
            OFF(Group, m_notify_handler);
            OFF(Group, m_schema_change_handler);
            OFF(Group, m_tables_to_clear);
            {
                using ClusterTreeIterator = ClusterTree::Iterator;
                SZ(ClusterTreeIterator);
                OFF(ClusterTreeIterator, m_storage_version);
                OFF(ClusterTreeIterator, m_leaf);
                OFF(ClusterTreeIterator, m_state);
                OFF(ClusterTreeIterator, m_instance_version);
                OFF(ClusterTreeIterator, m_leaf_invalid);
                OFF(ClusterTreeIterator, m_position);
                OFF(ClusterTreeIterator, m_leaf_start_pos);
                OFF(ClusterTreeIterator, m_key);
                OFF(ClusterTreeIterator, m_obj);
            }
            std::printf("pub const Group_s_hist_version_ndx: usize = %zu;\n", Group::s_hist_version_ndx);
            std::printf("pub const Group_s_sync_file_id_ndx: usize = %zu;\n", Group::s_sync_file_id_ndx);
            std::printf("pub const Group_s_group_max_size: usize = %zu;\n", Group::s_group_max_size);
            std::printf("pub const Group_max_table_name_length: usize = %zu;\n", Group::max_table_name_length);
            std::printf("pub const Group_g_current_file_format_version: i32 = %d;\n", Group::g_current_file_format_version);
            SZ(TableKeyIterator);
            OFF(TableKeyIterator, m_group);
            OFF(TableKeyIterator, m_pos);
            OFF(TableKeyIterator, m_index_in_group);
            OFF(TableKeyIterator, m_table_key);
            std::printf("pub const Group_TableWriter_SIZE: usize = %zu;\n", sizeof(Group::TableWriter));
            std::printf("pub const Group_TableWriter_m_group: usize = %zu;\n", offsetof(Group::TableWriter, m_group));
            std::printf("pub const Group_DefaultTableWriter_SIZE: usize = %zu;\n", sizeof(Group::DefaultTableWriter));
            std::printf("pub const Group_DefaultTableWriter_m_should_write_history: usize = %zu;\n", offsetof(Group::DefaultTableWriter, m_should_write_history));
            std::printf("pub const Group_HistoryInfo_SIZE: usize = %zu;\n", sizeof(Group::TableWriter::HistoryInfo));
            SZ(Table);
            OFF(Table, m_tombstones);
            OFF(Table, m_repl);
            OFF(Table, m_is_frozen);
            OFF(Table, m_own_ref);
            OFF(Allocator, m_debug_watch);
            OFF(WrappedAllocator, m_alloc);
            std::printf("pub const Table_cookie_void: u64 = %llu;\n", (unsigned long long)Table::cookie_void);
            std::printf("pub const Table_cookie_removed: u64 = %llu;\n", (unsigned long long)Table::cookie_removed);
            std::printf("pub const Table_cookie_transaction_ended: u64 = %llu;\n", (unsigned long long)Table::cookie_transaction_ended);
            using TransactLogParser = _impl::TransactLogParser;
            SZ(TransactLogParser);
            OFF(TransactLogParser, m_input_buffer);
            OFF(TransactLogParser, m_input);
            OFF(TransactLogParser, m_input_begin);
            OFF(TransactLogParser, m_input_end);
            OFF(TransactLogParser, m_string_buffer);
            std::printf("pub const Table_max_string_size: usize = %zu;\n", size_t(Table::max_string_size));
        }
        {
            alignas(Transaction) static char tbuf[sizeof(Transaction)];
            auto* t = reinterpret_cast<Transaction*>(tbuf);
            const Group* g = t;
            std::printf("pub const Transaction_GROUP_BASE: usize = %zu;\n",
                        size_t(reinterpret_cast<const char*>(g) - tbuf));
        }
        std::printf("pub const Mixed_TYPE_TYPEDLINK: u32 = %d;\n", int(type_TypedLink) + 1);
        std::printf("pub const ColAttr_Nullable: u32 = %d;\n", int(col_attr_Nullable));
        std::printf("pub const Table_UpdateMode_all: i32 = %d;\n", int(Table::UpdateMode::all));
        std::printf("pub const IndexType_None: i32 = %d;\n", int(IndexType::None));
        std::printf("pub const CollectionType_List: u32 = %d;\n", int(CollectionType::List));
        std::printf("pub const CollectionType_Set: u32 = %d;\n", int(CollectionType::Set));
        std::printf("pub const CollectionType_Dictionary: u32 = %d;\n", int(CollectionType::Dictionary));
        std::optional<CollectionType> oc = CollectionType::List;
        std::uint64_t ow = 0;
        static_assert(sizeof(oc) == 8);
        std::memcpy(&ow, &oc, sizeof(oc));
        std::printf("pub const OptionalCollectionType_List_BITS: u64 = %llu;\n", (unsigned long long)(ow & 0xFFFFFFFFFFull));
    }
    {
        // table_view.cpp: TableView, the descriptors it applies, and the
        // Sorter / IndexPair scratch it builds in apply_descriptors().
        auto slot = [](auto pmf) {
            std::uintptr_t words[2];
            std::memcpy(words, &pmf, sizeof(words));
            return size_t(words[0] - 1);
        };
        SZ(TableView);
        OFF(TableView, m_table);
        OFF(TableView, m_source_column_key);
        OFF(TableView, m_linked_obj);
        OFF(TableView, m_collection_source);
        OFF(TableView, m_descriptor_ordering);
        OFF(TableView, m_query);
        OFF(TableView, m_limit);
        OFF(TableView, m_last_seen_versions);
        OFF(TableView, m_key_values);
        OFF(TableView, m_race_detector);
        OFF(KeyValues, m_attached);
        SZ(Query);
        OFF(Query, m_table);
        OFF(Query, m_view);
        OFF(Query, m_source_table_view);
        SZ(DescriptorOrdering);
        OFF(DescriptorOrdering, m_descriptors);
        using IndexPair = BaseDescriptor::IndexPair;
        SZ(IndexPair);
        OFF(IndexPair, key_for_object);
        OFF(IndexPair, index_in_view);
        OFF(IndexPair, cached_value);
        using Sorter = BaseDescriptor::Sorter;
        SZ(Sorter);
        OFF(Sorter, m_columns);
        OFF(Sorter, m_cache);
        using SortColumn = BaseDescriptor::Sorter::SortColumn;
        SZ(SortColumn);
        OFF(SortColumn, translated_keys);
        OFF(SortColumn, col_key);
        OFF(SortColumn, ascending);
        SZ(ExtendedColumnKey);
        OFF(ExtendedColumnKey, m_colkey);
        OFF(ExtendedColumnKey, m_index);
        SZ(SortDescriptor);
        OFF(SortDescriptor, m_ascending);
        SZ(DistinctDescriptor);
        OFF(ColumnsDescriptor, m_column_keys);
        SZ(LimitDescriptor);
        OFF(LimitDescriptor, m_limit);
        SZ(FilterDescriptor);
        OFF(FilterDescriptor, m_predicate);
        std::printf("pub const StdFunction_SIZE: usize = %zu;\n", sizeof(std::function<bool(const Obj&)>));
        std::printf("pub const BaseDescriptor_need_indexpair_VSLOT: usize = %zu;\n", slot(&BaseDescriptor::need_indexpair));
        std::printf("pub const BaseDescriptor_get_type_VSLOT: usize = %zu;\n", slot(&BaseDescriptor::get_type));
        std::printf("pub const BaseDescriptor_sorter_VSLOT: usize = %zu;\n", slot(&BaseDescriptor::sorter));
        void (BaseDescriptor::*ex_ip)(BaseDescriptor::IndexPairs&, const Sorter&, const BaseDescriptor*) const =
            &BaseDescriptor::execute;
        void (BaseDescriptor::*ex_kv)(const Table&, KeyValues&, const BaseDescriptor*) const = &BaseDescriptor::execute;
        std::printf("pub const BaseDescriptor_execute_indexpairs_VSLOT: usize = %zu;\n", slot(ex_ip));
        std::printf("pub const BaseDescriptor_execute_keyvalues_VSLOT: usize = %zu;\n", slot(ex_kv));
        std::printf("pub const ObjList_size_VSLOT: usize = %zu;\n", slot(&ObjList::size));
        std::printf("pub const ObjList_get_key_VSLOT: usize = %zu;\n", slot(&ObjList::get_key));
        std::printf("pub const ObjList_sync_if_needed_VSLOT: usize = %zu;\n", slot(&ObjList::sync_if_needed));
        std::printf("pub const ObjList_clone_obj_list_VSLOT: usize = %zu;\n", slot(&ObjList::clone_obj_list));
        std::printf("pub const ObjList_get_owning_obj_VSLOT: usize = %zu;\n", slot(&ObjList::get_owning_obj));
        std::printf("pub const ObjList_get_owning_col_key_VSLOT: usize = %zu;\n", slot(&ObjList::get_owning_col_key));
        std::printf("pub const DescriptorType_Limit: i32 = %d;\n", int(DescriptorType::Limit));
        std::printf("pub const PayloadPolicy_Stay: i32 = %d;\n", int(PayloadPolicy::Stay));
        std::printf("pub const PayloadPolicy_Move: i32 = %d;\n", int(PayloadPolicy::Move));
        std::printf("pub const PayloadPolicy_Copy: i32 = %d;\n", int(PayloadPolicy::Copy));
        std::printf("pub const SortDescriptor_MergeMode_prepend: i32 = %d;\n", int(SortDescriptor::MergeMode::prepend));
        {
            // Transaction::get_version_of_current_transaction() is inline: read
            // it from a buffer whose word i holds i.
            alignas(Transaction) static std::uint64_t tw[sizeof(Transaction) / 8];
            for (size_t i = 0; i < sizeof(tw) / 8; ++i)
                tw[i] = i;
            auto v = reinterpret_cast<Transaction*>(tw)->get_version_of_current_transaction();
            std::printf("pub const Transaction_read_lock_version: usize = %zu;\n", size_t(v.version * 8));
        }
        std::printf("pub const ColType_Int: i64 = %d;\npub const ColType_Float: i64 = %d;\n", int(col_type_Int),
                    int(col_type_Float));
        std::printf("pub const ColType_Double: i64 = %d;\npub const ColType_Timestamp: i64 = %d;\n",
                    int(col_type_Double), int(col_type_Timestamp));
        std::printf("pub const ColType_Decimal: i64 = %d;\npub const ColType_Mixed: i64 = %d;\n",
                    int(col_type_Decimal), int(col_type_Mixed));
        {
            unsigned long long mask = 0;
            for (auto a : {col_attr_List, col_attr_Set, col_attr_Dictionary}) {
                ColumnAttrMask m;
                m.set(a);
                mask |= ColKey(ColKey::Idx{0}, col_type_Int, m, 0).value;
            }
            std::printf("pub const ColKey_collection_mask: u64 = %llu;\n", mask);
        }
        std::printf("pub const Mixed_TYPE_DOUBLE: u32 = %d;\n", int(type_Double) + 1);
        std::printf("pub const Mixed_TYPE_TIMESTAMP: u32 = %d;\n", int(type_Timestamp) + 1);
        std::printf("pub const Mixed_TYPE_FLOAT: u32 = %d;\n", int(type_Float) + 1);
        std::printf("pub const PathElement_Type_all: i32 = %d;\n", int(PathElement::Type::all));
    }
    {
        // util/logger.cpp: LogCategory and the Logger subclasses it defines.
        using namespace realm::util;
        SZ(LogCategory);
        OFF(LogCategory, m_name);
        OFF(LogCategory, m_default_level);
        OFF(LogCategory, m_children);
        std::printf("pub const LogCategory_nb_categories: usize = %zu;\n", LogCategory::nb_categories);
        SZ(Logger);
        SZ(StderrLogger);
        SZ(StreamLogger);
        SZ(ThreadSafeLogger);
        OFF(ThreadSafeLogger, m_mutex);
        OFF(ThreadSafeLogger, m_base_logger_ptr);
        SZ(PrefixLogger);
        OFF(PrefixLogger, m_prefix);
        OFF(PrefixLogger, m_owned_logger);
        OFF(PrefixLogger, m_chained_logger);
        SZ(LocalThresholdLogger);
        OFF(LocalThresholdLogger, m_chained_logger);
        std::printf("pub const PthreadMutex_SIZE: usize = %zu;\n", sizeof(pthread_mutex_t));
        std::printf("pub const StdMutex_SIZE: usize = %zu;\n", sizeof(std::mutex));
        using SpInplaceStderr = std::_Sp_counted_ptr_inplace<StderrLogger, std::allocator<void>, __gnu_cxx::_S_atomic>;
        SZ(SpInplaceStderr);
        std::printf("pub const LogLevel_warn: i32 = %d;\n", int(Logger::Level::warn));
        std::printf("pub const LogLevel_fatal: i32 = %d;\n", int(Logger::Level::fatal));
        std::printf("pub const LogLevel_off: i32 = %d;\n", int(Logger::Level::off));
    }
    {
        // set.cpp: Set<T>/LnkSet member offsets and the virtual slots it calls.
        auto slot = [](auto pmf) {
            std::uintptr_t words[2];
            std::memcpy(words, &pmf, sizeof(words));
            return size_t(words[0] - 1);
        };
        using SetImpl = CollectionBaseImpl<SetBase>;
        OFF(SetBase, m_tree);
        OFF(SetImpl, m_obj_mem);
        OFF(SetImpl, m_col_key);
        OFF(SetImpl, m_parent);
        OFF(SetImpl, m_col_parent);
        OFF(SetImpl, m_index);
        OFF(SetImpl, m_content_version);
        OFF(SetImpl, m_last_content_version);
        OFF(SetImpl, m_parent_version);
        OFF(SetImpl, m_nullable);
        OFF(SetImpl, m_alloc);
        OFF(LnkSet, m_set);
        OFF(LnkSet, m_unresolved);
        {
            alignas(Set<ObjKey>) static char sbuf[sizeof(Set<ObjKey>)];
            auto* s = reinterpret_cast<Set<ObjKey>*>(sbuf);
            const SetImpl* si = s;
            const SetBase* sb = s;
            const CollectionBase* cb = s;
            std::printf("pub const SetObjKey_IMPL_BASE: usize = %zu;\n", size_t(reinterpret_cast<const char*>(si) - sbuf));
            std::printf("pub const SetObjKey_SETBASE_BASE: usize = %zu;\n", size_t(reinterpret_cast<const char*>(sb) - sbuf));
            std::printf("pub const SetObjKey_COLLECTION_BASE: usize = %zu;\n", size_t(reinterpret_cast<const char*>(cb) - sbuf));
        }
        {
            alignas(ObjCollectionParent) static char pbuf[sizeof(ObjCollectionParent)];
            auto* p = reinterpret_cast<ObjCollectionParent*>(pbuf);
            const Obj* o = p;
            std::printf("pub const ObjCollectionParent_OBJ_BASE: usize = %zu;\n", size_t(reinterpret_cast<const char*>(o) - pbuf));
        }
        std::printf("pub const CollectionBase_get_any_VSLOT: usize = %zu;\n", slot(static_cast<Mixed (CollectionBase::*)(size_t) const>(&CollectionBase::get_any)));
        std::printf("pub const CollectionBase_clear_VSLOT: usize = %zu;\n", slot(&CollectionBase::clear));
        std::pair<size_t, bool> (SetBase::*sea)(Mixed) = &SetBase::erase_any;
        std::printf("pub const SetBase_erase_any_VSLOT: usize = %zu;\n", slot(sea));
        std::printf("pub const CollectionParent_get_table_VSLOT: usize = %zu;\n", slot(&CollectionParent::get_table));
        std::printf("pub const CollectionParent_get_object_VSLOT: usize = %zu;\n", slot(&CollectionParent::get_object));
        std::printf("pub const BPlusTreeBase_erase_VSLOT: usize = %zu;\n", slot(&BPlusTreeBase::erase));
        std::printf("pub const BPlusTreeBase_swap_VSLOT: usize = %zu;\n", slot(&BPlusTreeBase::swap));
        std::printf("pub const Replication_set_insert_VSLOT: usize = %zu;\n", slot(&Replication::set_insert));
        // unit 85: group.cpp
        std::printf("pub const Replication_add_class_VSLOT: usize = %zu;\n", slot(&Replication::add_class));
        std::printf("pub const Replication_add_class_with_primary_key_VSLOT: usize = %zu;\n", slot(&Replication::add_class_with_primary_key));
        std::printf("pub const Replication_erase_class_VSLOT: usize = %zu;\n", slot(&Replication::erase_class));
        std::printf("pub const Replication_rename_class_VSLOT: usize = %zu;\n", slot(&Replication::rename_class));
        std::printf("pub const Replication_get_history_type_VSLOT: usize = %zu;\n", slot(&Replication::get_history_type));
        std::printf("pub const Group_is_frozen_VSLOT: usize = %zu;\n", slot(&Group::is_frozen));
        std::printf("pub const Group_get_repl_VSLOT: usize = %zu;\n", slot(&Group::get_repl));
        std::printf("pub const TableWriter_write_names_VSLOT: usize = %zu;\n", slot(&Group::TableWriter::write_names));
        std::printf("pub const TableWriter_write_tables_VSLOT: usize = %zu;\n", slot(&Group::TableWriter::write_tables));
        std::printf("pub const TableWriter_write_history_VSLOT: usize = %zu;\n", slot(&Group::TableWriter::write_history));
        std::printf("pub const Replication_set_erase_VSLOT: usize = %zu;\n", slot(&Replication::set_erase));
        std::printf("pub const Replication_set_clear_VSLOT: usize = %zu;\n", slot(&Replication::set_clear));
        std::printf("pub const JSONOutputMode_xjson_plus: i32 = %d;\n", int(output_mode_xjson_plus));
        std::printf("pub const CascadeState_Mode_All: i32 = %d;\n", int(CascadeState::Mode::All));
        std::printf("pub const CascadeState_Mode_Strong: i32 = %d;\n", int(CascadeState::Mode::Strong));
        SZ(CascadeState);
        OFF(CascadeState, m_mode);
        OFF(CascadeState, m_to_be_deleted);
        std::printf("pub const UpdateStatus_Detached: i32 = %d;\n", int(UpdateStatus::Detached));
        SZ(LnkSet);
        using BTM = BPlusTree<Mixed>;
        using BTL = BPlusTree<ObjLink>;
        std::printf("pub const BPlusTreeMixed_m_leaf_cache: usize = %zu;\n", offsetof(BTM, m_leaf_cache));
        std::printf("pub const BPlusTreeObjLink_m_leaf_cache: usize = %zu;\n", offsetof(BTL, m_leaf_cache));
        {
            alignas(BTM::LeafNode) static char lbuf[sizeof(BTM::LeafNode)];
            auto* leaf = reinterpret_cast<BTM::LeafNode*>(lbuf);
            ArrayMixed* arr = leaf;
            std::printf("pub const BPlusTreeMixed_LeafNode_ARRAY_BASE: usize = %zu;\n",
                        size_t(reinterpret_cast<char*>(arr) - lbuf));
        }
        {
            alignas(BTL::LeafNode) static char lbuf[sizeof(BTL::LeafNode)];
            auto* leaf = reinterpret_cast<BTL::LeafNode*>(lbuf);
            ArrayTypedLink* arr = leaf;
            std::printf("pub const BPlusTreeObjLink_LeafNode_ARRAY_BASE: usize = %zu;\n",
                        size_t(reinterpret_cast<char*>(arr) - lbuf));
        }
        {
            // collection.cpp
            using QCB = Collection::QueryCtrlBlock;
            std::printf("pub const QueryCtrlBlock_SIZE: usize = %zu;\n", sizeof(QCB));
            std::printf("pub const QueryCtrlBlock_path: usize = %zu;\n", offsetof(QCB, path));
            std::printf("pub const QueryCtrlBlock_matches: usize = %zu;\n", offsetof(QCB, matches));
            std::printf("pub const QueryCtrlBlock_path_only_unary_keys: usize = %zu;\n", offsetof(QCB, path_only_unary_keys));
            std::printf("pub const QueryCtrlBlock_alloc: usize = %zu;\n", offsetof(QCB, alloc));
            std::printf("pub const QueryCtrlBlock_group: usize = %zu;\n", offsetof(QCB, group));
            std::printf("pub const PathElement_Type_index: i32 = %d;\n", int(PathElement::Type::index));
            std::printf("pub const Collection_SIZE: usize = %zu;\n", sizeof(Collection));
            std::printf("pub const ColKey_null_value: i64 = %lld;\n", (long long)ColKey::null_value);
            std::printf("pub const UpdateStatus_Updated: i32 = %d;\n", int(UpdateStatus::Updated));
            using BTS = BPlusTree<StringData>;
            using BTK = BPlusTree<ObjKey>;
            std::printf("pub const BPlusTreeString_SIZE: usize = %zu;\n", sizeof(BTS));
            std::printf("pub const BPlusTreeMixed_SIZE: usize = %zu;\n", sizeof(BTM));
            std::printf("pub const BPlusTreeObjKey_m_leaf_cache: usize = %zu;\n", offsetof(BTK, m_leaf_cache));
            {
                alignas(BTS::LeafNode) static char lbuf[sizeof(BTS::LeafNode)];
                auto* leaf = reinterpret_cast<BTS::LeafNode*>(lbuf);
                ArrayString* arr = leaf;
                BPlusTreeNode* node = leaf;
                std::printf("pub const BPlusTreeString_LeafNode_ARRAY_BASE: usize = %zu;\n",
                            size_t(reinterpret_cast<char*>(arr) - lbuf));
                std::printf("pub const BPlusTreeString_LeafNode_NODE_BASE: usize = %zu;\n",
                            size_t(reinterpret_cast<char*>(node) - lbuf));
            }
            {
                alignas(BTK::LeafNode) static char lbuf[sizeof(BTK::LeafNode)];
                auto* leaf = reinterpret_cast<BTK::LeafNode*>(lbuf);
                Array* arr = leaf;
                BPlusTreeNode* node = leaf;
                std::printf("pub const BPlusTreeObjKey_LeafNode_ARRAY_BASE: usize = %zu;\n",
                            size_t(reinterpret_cast<char*>(arr) - lbuf));
                std::printf("pub const BPlusTreeObjKey_LeafNode_NODE_BASE: usize = %zu;\n",
                            size_t(reinterpret_cast<char*>(node) - lbuf));
            }
        }
    }
    {
        // index_string.cpp
        SZ(StringIndex);
        OFF(StringIndex, m_target_column);
        OFF(StringIndex, m_root_array);
        OFF(StringIndex, m_array);
        SZ(IndexArray);
        SZ(InternalFindResult);
        SZ(ClusterColumn);
        OFF(ClusterColumn, m_cluster_tree);
        OFF(ClusterColumn, m_column_key);
        OFF(ClusterColumn, m_tokenize);
        OFF(ClusterColumn, m_full_word);
        OFF(ClusterTree, m_size);
        OFF(ClusterTree, m_owner);
        OFF(ClusterTree, m_top_position_for_cluster_tree);
        SZ(ClusterTree);
        using LstString = Lst<StringData>;
        SZ(LstString);
        std::printf("pub const RbTree_SIZE: usize = %zu;\n", sizeof(std::set<int64_t>));
    }
    {
        // object_converter.cpp (unit 91)
        auto slot = [](auto pmf) {
            std::uintptr_t words[2];
            std::memcpy(words, &pmf, sizeof(words));
            return size_t(words[0] - 1);
        };
        using namespace realm::converters;
        using IRVC = InterRealmValueConverter;
        using ConversionResult = IRVC::ConversionResult;
        using IROC = InterRealmObjectConverter;
        SZ(IRVC);
        OFF(IRVC, m_dst_link_table);
        OFF(IRVC, m_src_table);
        OFF(IRVC, m_dst_table);
        OFF(IRVC, m_src_col);
        OFF(IRVC, m_dst_col);
        OFF(IRVC, m_opposite_of_src);
        OFF(IRVC, m_opposite_of_dst);
        OFF(IRVC, m_embedded_converter);
        OFF(IRVC, m_is_embedded_link);
        OFF(IRVC, m_primitive_types_only);
        SZ(ConversionResult);
        OFF(ConversionResult, converted_value);
        OFF(ConversionResult, requires_new_embedded_object);
        OFF(ConversionResult, src_embedded_to_check);
        using EmbeddedToCheck = EmbeddedObjectConverter::EmbeddedToCheck;
        SZ(EmbeddedToCheck);
        OFF(EmbeddedToCheck, embedded_in_src);
        OFF(EmbeddedToCheck, embedded_in_dst);
        SZ(EmbeddedObjectConverter);
        SZ(IROC);
        OFF(IROC, m_embedded_tracker);
        OFF(IROC, m_columns_cache);
        using ConverterPair = std::pair<TableKey, IROC>;
        SZ(ConverterPair);
        std::printf("pub const ConverterPair_second: usize = %zu;\n", offsetof(ConverterPair, second));
        using LstMixed = Lst<Mixed>;
        SZ(LstMixed);
        OFF(LstMixed, m_tree);
        OFF(LnkLst, m_list);
        OFF(LnkLst, m_unresolved);
        using LstObjKey = Lst<ObjKey>;
        OFF(LstObjKey, m_tree);
        using DictIter = Dictionary::Iterator;
        SZ(DictIter);
        OFF(DictIter, m_ndx);
        std::printf("pub const LstBase_get_data_type_VSLOT: usize = %zu;\n", slot(&LstBase::get_data_type));
        std::printf("pub const LstBase_get_any_VSLOT: usize = %zu;\n", slot(static_cast<Mixed (LstBase::*)(size_t) const>(&LstBase::get_any)));
        std::printf("pub const LstBase_set_any_VSLOT: usize = %zu;\n", slot(&LstBase::set_any));
        void (LstBase::*lrm)(size_t, size_t) = &LstBase::remove;
        std::printf("pub const LstBase_remove_range_VSLOT: usize = %zu;\n", slot(lrm));
        std::printf("pub const LstBase_size_VSLOT: usize = %zu;\n", slot(&LstBase::size));
        std::printf("pub const SetBase_sort_VSLOT: usize = %zu;\n", slot(&SetBase::sort));
        std::printf("pub const SetBase_get_any_VSLOT: usize = %zu;\n", slot(static_cast<Mixed (SetBase::*)(size_t) const>(&SetBase::get_any)));
    }
    {
        // geospatial.cpp (unit 92). Geospatial's members are private: the
        // variant index is the byte that tracks get_type() across all five
        // alternatives, and m_region is the word that contains() fills in.
        SZ(GeoPoint);
        OFF(GeoPoint, longitude);
        OFF(GeoPoint, latitude);
        OFF(GeoPoint, altitude);
        SZ(GeoBox);
        OFF(GeoBox, lo);
        OFF(GeoBox, hi);
        SZ(GeoCircle);
        OFF(GeoCircle, radius_radians);
        OFF(GeoCircle, center);
        SZ(GeoPolygon);
        OFF(GeoPolygon, points);
        SZ(Geospatial);
        SZ(GeoRegion);
        using LstDouble = Lst<double>;
        SZ(LstDouble);
        {
            std::vector<Geospatial> all;
            all.emplace_back();
            all.emplace_back(GeoPoint{1, 2});
            all.emplace_back(GeoBox{GeoPoint{1, 2}, GeoPoint{3, 4}});
            all.emplace_back(GeoPolygon{{{GeoPoint{1, 2}, GeoPoint{3, 4}, GeoPoint{5, 6}, GeoPoint{1, 2}}}});
            all.emplace_back(GeoCircle{0.5, GeoPoint{1, 2}});
            size_t index_off = SIZE_MAX;
            for (size_t k = 0; k < sizeof(Geospatial) && index_off == SIZE_MAX; ++k) {
                bool ok = true;
                for (auto& g : all)
                    ok = ok && reinterpret_cast<const unsigned char*>(&g)[k] == uint8_t(g.get_type());
                if (ok)
                    index_off = k;
            }
            std::printf("pub const Geospatial_m_index: usize = %zu;\n", index_off);
            Geospatial c(GeoCircle{0.5, GeoPoint{1, 2}});
            uint64_t before[sizeof(Geospatial) / 8];
            std::memcpy(before, &c, sizeof(before));
            (void)c.contains(GeoPoint{1, 2});
            uint64_t after[sizeof(Geospatial) / 8];
            std::memcpy(after, &c, sizeof(after));
            size_t region_off = SIZE_MAX;
            for (size_t w = 0; w < sizeof(Geospatial) / 8; ++w)
                if (before[w] == 0 && after[w] != 0)
                    region_off = w * 8;
            std::printf("pub const Geospatial_m_region: usize = %zu;\n", region_off);
        }
    }
    {
        auto slot = [](auto pmf) {
            std::uintptr_t words[2];
            std::memcpy(words, &pmf, sizeof(words));
            return size_t(words[0] - 1);
        };
        // dictionary.cpp (unit 94). Dictionary is CollectionBaseImpl<DictionaryBase>
        // (CollectionBase vptr, ArrayParent, then the CollectionBaseImpl members)
        // followed by the CollectionParent base and Dictionary's own members.
        alignas(Dictionary) static char dbuf[sizeof(Dictionary)];
        auto* d = reinterpret_cast<Dictionary*>(dbuf);
        auto base_of = [&](const void* b) { return size_t(reinterpret_cast<const char*>(b) - dbuf); };
        std::printf("pub const Dictionary_ARRAYPARENT_BASE: usize = %zu;\n",
                    base_of(static_cast<const ArrayParent*>(d)));
        std::printf("pub const Dictionary_COLLECTIONPARENT_BASE: usize = %zu;\n",
                    base_of(static_cast<const CollectionParent*>(d)));
        OFF(Dictionary, m_obj_mem);
        OFF(Dictionary, m_col_parent);
        OFF(Dictionary, m_index);
        OFF(Dictionary, m_col_key);
        OFF(Dictionary, m_content_version);
        OFF(Dictionary, m_last_content_version);
        OFF(Dictionary, m_parent_version);
        OFF(Dictionary, m_nullable);
        OFF(Dictionary, m_parent);
        OFF(Dictionary, m_alloc);
        OFF(Dictionary, m_dictionary_top);
        OFF(Dictionary, m_keys);
        OFF(Dictionary, m_values);
        OFF(Dictionary, m_key_type);
        SZ(CollectionParent);
        OFF(CollectionParent, m_level);
        SZ(ObjCollectionParent);
        SZ(DictionaryLinkValues);
        OFF(DictionaryLinkValues, m_source);
        OFF(DictionaryLinkValues, m_unresolved);
        alignas(DictionaryLinkValues) static char lbuf[sizeof(DictionaryLinkValues)];
        auto* l = reinterpret_cast<DictionaryLinkValues*>(lbuf);
        std::printf("pub const DictionaryLinkValues_OBJLIST_BASE: usize = %zu;\n",
                    size_t(reinterpret_cast<const char*>(static_cast<const ObjList*>(l)) - lbuf));
        SZ(DummyParent);
        OFF(DummyParent, m_obj);
        OFF(DummyParent, m_ref);
        SZ(StablePath);
        SZ(FullPath);
        OFF(FullPath, top_objkey);
        OFF(FullPath, path_from_top);
        using DictIter = Dictionary::Iterator;
        OFF(DictIter, m_val);
        OFF(DictIter, m_list);
        using DictPair = std::pair<Dictionary::Iterator, bool>;
        std::printf("pub const DictionaryInsertResult_second: usize = %zu;\n", offsetof(DictPair, second));
        std::printf("pub const CollectionParent_update_if_needed_VSLOT: usize = %zu;\n",
                    slot(&CollectionParent::update_if_needed));
        std::printf("pub const CollectionParent_parent_version_VSLOT: usize = %zu;\n",
                    slot(&CollectionParent::parent_version));
        std::printf("pub const CollectionParent_update_content_version_VSLOT: usize = %zu;\n",
                    slot(&CollectionParent::update_content_version));
        std::printf("pub const CollectionParent_get_collection_ref_VSLOT: usize = %zu;\n",
                    slot(&CollectionParent::get_collection_ref));
        std::printf("pub const CollectionParent_check_collection_ref_VSLOT: usize = %zu;\n",
                    slot(&CollectionParent::check_collection_ref));
        std::printf("pub const CollectionParent_set_collection_ref_VSLOT: usize = %zu;\n",
                    slot(&CollectionParent::set_collection_ref));
        std::printf("pub const CollectionParent_add_index_VSLOT: usize = %zu;\n", slot(&CollectionParent::add_index));
        std::printf("pub const CollectionParent_get_path_VSLOT: usize = %zu;\n", slot(&CollectionParent::get_path));
        std::printf("pub const CollectionParent_get_short_path_VSLOT: usize = %zu;\n",
                    slot(&CollectionParent::get_short_path));
        std::printf("pub const CollectionParent_get_stable_path_VSLOT: usize = %zu;\n",
                    slot(&CollectionParent::get_stable_path));
        std::printf("pub const Replication_dictionary_insert_VSLOT: usize = %zu;\n",
                    slot(&Replication::dictionary_insert));
        std::printf("pub const Replication_dictionary_set_VSLOT: usize = %zu;\n", slot(&Replication::dictionary_set));
        std::printf("pub const Replication_dictionary_erase_VSLOT: usize = %zu;\n",
                    slot(&Replication::dictionary_erase));
        std::printf("pub const Replication_dictionary_clear_VSLOT: usize = %zu;\n",
                    slot(&Replication::dictionary_clear));
        std::printf("pub const BPlusTreeNode_verify_VSLOT: usize = %zu;\n", slot(&BPlusTreeNode::verify));
        std::printf("pub const BPlusTreeNode_get_tree_size_VSLOT: usize = %zu;\n",
                    slot(&BPlusTreeNode::get_tree_size));
        std::printf("pub const BPlusTreeNode_is_leaf_VSLOT: usize = %zu;\n", slot(&BPlusTreeNode::is_leaf));
        std::printf("pub const ClusterTree_get_root_from_parent_VSLOT: usize = %zu;\n",
                    slot(&ClusterTree::get_root_from_parent));
        std::printf("pub const CollectionBase_to_json_VSLOT: usize = %zu;\n", slot(&CollectionBase::to_json));
        std::printf("pub const CollectionBase_is_null_VSLOT: usize = %zu;\n", slot(&CollectionBase::is_null));
        std::printf("pub const CollectionBase_has_changed_VSLOT: usize = %zu;\n", slot(&CollectionBase::has_changed));
        std::printf("pub const CollectionBase_is_attached_VSLOT: usize = %zu;\n", slot(&CollectionBase::is_attached));
        std::printf("pub const CollectionBase_find_any_VSLOT: usize = %zu;\n", slot(&CollectionBase::find_any));
        std::printf("pub const CollectionBase_sort_VSLOT: usize = %zu;\n", slot(&CollectionBase::sort));
        std::printf("pub const CollectionBase_distinct_VSLOT: usize = %zu;\n", slot(&CollectionBase::distinct));
        std::printf("pub const CollectionBase_min_VSLOT: usize = %zu;\n", slot(&CollectionBase::min));
        std::printf("pub const CollectionBase_max_VSLOT: usize = %zu;\n", slot(&CollectionBase::max));
        std::printf("pub const CollectionBase_sum_VSLOT: usize = %zu;\n", slot(&CollectionBase::sum));
        std::printf("pub const CollectionBase_avg_VSLOT: usize = %zu;\n", slot(&CollectionBase::avg));
        void (CollectionBase::*so1)(const Obj&, ColKey) = &CollectionBase::set_owner;
        void (CollectionBase::*so2)(std::shared_ptr<CollectionParent>, CollectionParent::Index) =
            &CollectionBase::set_owner;
        std::printf("pub const CollectionBase_set_owner_obj_VSLOT: usize = %zu;\n", slot(so1));
        std::printf("pub const CollectionBase_set_owner_parent_VSLOT: usize = %zu;\n", slot(so2));
        std::printf("pub const CollectionBase_get_list_VSLOT: usize = %zu;\n", slot(&CollectionBase::get_list));
        std::printf("pub const CollectionBase_get_dictionary_VSLOT: usize = %zu;\n",
                    slot(&CollectionBase::get_dictionary));
        std::printf("pub const CollectionBase_insert_collection_VSLOT: usize = %zu;\n",
                    slot(&CollectionBase::insert_collection));
        std::printf("pub const CollectionBase_set_collection_VSLOT: usize = %zu;\n",
                    slot(&CollectionBase::set_collection));
        std::printf("pub const LstBase_move_VSLOT: usize = %zu;\n", slot(&LstBase::move));
    }
    {
        // query_engine.cpp (unit 95)
        auto slot = [](auto pmf) {
            std::size_t raw;
            std::memcpy(&raw, &pmf, sizeof(raw));
            return raw - 1;
        };
        SZ(ParentNode);
        OFF(ParentNode, m_child);
        OFF(ParentNode, m_children);
        OFF(ParentNode, m_condition_column_key);
        OFF(ParentNode, m_dD);
        OFF(ParentNode, m_dT);
        OFF(ParentNode, m_probes);
        OFF(ParentNode, m_matches);
        OFF(ParentNode, m_table);
        OFF(ParentNode, m_cluster);
        OFF(ParentNode, m_state);
        SZ(IndexEvaluator);
        OFF(IndexEvaluator, m_index_matches);
        OFF(IndexEvaluator, m_actual_key);
        OFF(IndexEvaluator, m_last_start_key);
        OFF(IndexEvaluator, m_results_start);
        OFF(IndexEvaluator, m_results_ndx);
        OFF(IndexEvaluator, m_results_end);
        OFF(IndexEvaluator, m_matching_keys);
        using OptIndexEvaluator = std::optional<IndexEvaluator>;
        SZ(OptIndexEvaluator);
        SZ(MixedNodeBase);
        OFF(MixedNodeBase, m_value);
        OFF(MixedNodeBase, m_buffer);
        OFF(MixedNodeBase, m_leaf);
        OFF(MixedNodeBase, m_value_is_null);
        using MixedNodeEqual = MixedNode<Equal>;
        using MixedNodeEqualIns = MixedNode<EqualIns>;
        SZ(MixedNodeEqual);
        OFF(MixedNodeEqual, m_index_evaluator);
        SZ(MixedNodeEqualIns);
        OFF(MixedNodeEqualIns, m_ucase);
        OFF(MixedNodeEqualIns, m_lcase);
        OFF(MixedNodeEqualIns, m_index_evaluator);
        OFF(MixedNodeEqualIns, m_index_matches);
        using OptArrayMixed = std::optional<ArrayMixed>;
        SZ(OptArrayMixed);
        SZ(StringNodeBase);
        OFF(StringNodeBase, m_value);
        OFF(StringNodeBase, m_leaf);
        OFF(StringNodeBase, m_string_value);
        OFF(StringNodeBase, m_is_string_enum);
        OFF(StringNodeBase, m_end_s);
        OFF(StringNodeBase, m_leaf_start);
        OFF(StringNodeBase, m_leaf_end);
        using OptArrayString = std::optional<ArrayString>;
        SZ(OptArrayString);
        SZ(StringNodeEqualBase);
        OFF(StringNodeEqualBase, m_index_evaluator);
        using StringNodeEqual = StringNode<Equal>;
        using StringNodeEqualIns = StringNode<EqualIns>;
        SZ(StringNodeEqual);
        OFF(StringNodeEqual, m_needles);
        OFF(StringNodeEqual, m_needle_storage);
        SZ(StringNodeEqualIns);
        OFF(StringNodeEqualIns, m_index_matches);
        OFF(StringNodeEqualIns, m_ucase);
        OFF(StringNodeEqualIns, m_lcase);
        OFF(StringNodeEqualIns, storage);
        SZ(StringNodeFulltext);
        OFF(StringNodeFulltext, m_index_matches);
        OFF(StringNodeFulltext, m_link_map);
        SZ(NotNode);
        OFF(NotNode, m_condition);
        OFF(NotNode, m_known_range_start);
        OFF(NotNode, m_known_range_end);
        OFF(NotNode, m_first_in_known_range);
        SZ(ExpressionNode);
        OFF(ExpressionNode, m_expression);
        SZ(LinksToNodeBase);
        OFF(LinksToNodeBase, m_target_keys);
        OFF(LinksToNodeBase, m_list);
        OFF(LinksToNodeBase, m_linklist);
        OFF(LinksToNodeBase, m_leaf);
        SZ(TwoColumnsNodeBase);
        OFF(TwoColumnsNodeBase, m_condition_column_key1);
        OFF(TwoColumnsNodeBase, m_condition_column_key2);
        OFF(TwoColumnsNodeBase, m_leaf1);
        OFF(TwoColumnsNodeBase, m_leaf2);
        SZ(LinkMap);
        OFF(LinkMap, m_link_types);
        OFF(LinkMap, m_only_unary_links);
        OFF(LinkMap, m_leaf);
        {
            // query_expression.cpp classes (unit 97). Template names go
            // through aliases so the macros can stringize them.
            using ValueInt = Value<int64_t>;
            using SizeOperatorInt = SizeOperator<int64_t>;
            using ColumnsLink = Columns<Link>;
            using ColumnsCollectionMixed = ColumnsCollection<Mixed>;
            using ColumnsDictionary = Columns<Dictionary>;
            using ColumnListSizeMixed = ColumnListSize<Mixed>;
            using ColumnListElementLengthMixed = ColumnListElementLength<Mixed>;
            using CollectionColumnAggregateMixedSum = CollectionColumnAggregate<Mixed, aggregate_operations::Sum<Mixed>>;
            using SubexprIndex = Subexpr::Index;
            auto base_off = [](auto* derived, auto* base) {
                return size_t(reinterpret_cast<const char*>(base) - reinterpret_cast<const char*>(derived));
            };
            alignas(16) static char buf[4096];
            SZ(ValueBase);
            OFF(ValueBase, m_from_list);
            OFF(ValueBase, m_cache);
            OFF(ValueBase, m_first);
            OFF(ValueBase, m_size);
            OFF(ValueBase, m_sorted);
            SZ(ValueInt);
            OFF(ValueInt, m_comparison_type);
            std::printf("pub const ValueInt_ValueBase: usize = %zu;\n",
                        base_off((ValueInt*)buf, static_cast<ValueBase*>((ValueInt*)buf)));
            SZ(SubexprIndex);
            SZ(LinkCount);
            OFF(LinkCount, m_link_map);
            OFF(LinkCount, m_column_key);
            SZ(SizeOperatorInt);
            OFF(SizeOperatorInt, m_expr);
            SZ(ColumnsLink);
            OFF(ColumnsLink, m_link_map);
            OFF(ColumnsLink, m_comparison_type);
            OFF(ColumnsLink, m_is_list);
            SZ(ColumnListBase);
            OFF(ColumnListBase, m_column_key);
            OFF(ColumnListBase, m_link_map);
            OFF(ColumnListBase, m_leaf);
            OFF(ColumnListBase, m_comparison_type);
            SZ(ColumnsCollectionMixed);
            std::printf("pub const ColumnsCollectionMixed_ColumnListBase: usize = %zu;\n",
                        base_off((ColumnsCollectionMixed*)buf,
                                 static_cast<ColumnListBase*>((ColumnsCollectionMixed*)buf)));
            OFF(ColumnsCollectionMixed, m_is_nullable_storage);
            OFF(ColumnsCollectionMixed, m_index);
            OFF(ColumnsCollectionMixed, m_list_refs);
            SZ(ColumnsDictionary);
            OFF(ColumnsDictionary, m_key_type);
            OFF(ColumnsDictionary, m_ctrl);
            SZ(ColumnDictionaryKeys);
            OFF(ColumnDictionaryKeys, m_key_type);
            OFF(ColumnDictionaryKeys, m_column_key);
            OFF(ColumnDictionaryKeys, m_link_map);
            OFF(ColumnDictionaryKeys, m_comparison_type);
            OFF(ColumnDictionaryKeys, m_leaf);
            OFF(ColumnDictionaryKeys, m_links);
            SZ(ColumnListSizeMixed);
            SZ(ColumnListElementLengthMixed);
            OFF(ColumnListElementLengthMixed, m_list);
            SZ(CollectionColumnAggregateMixedSum);
            OFF(CollectionColumnAggregateMixedSum, m_columns_collection);
            OFF(CollectionColumnAggregateMixedSum, m_dictionary_key_type);
            std::printf("pub const Subexpr_clone_VSLOT: usize = %zu;\n", slot(&Subexpr::clone));
            std::printf("pub const Subexpr_set_base_table_VSLOT: usize = %zu;\n", slot(&Subexpr::set_base_table));
            std::printf("pub const Subexpr_description_VSLOT: usize = %zu;\n", slot(&Subexpr::description));
            std::printf("pub const Subexpr_set_cluster_VSLOT: usize = %zu;\n", slot(&Subexpr::set_cluster));
            std::printf("pub const Subexpr_get_base_table_VSLOT: usize = %zu;\n", slot(&Subexpr::get_base_table));
            std::printf("pub const Subexpr_evaluate_VSLOT: usize = %zu;\n", slot(&Subexpr::evaluate));
            std::printf("pub const Subexpr_get_type_VSLOT: usize = %zu;\n", slot(&Subexpr::get_type));
        }
        using StringDataSet = std::unordered_set<StringData>;
        SZ(StringDataSet);
        SZ(OwnedBinaryData);
        SZ(QueryValue);
        SZ(SearchIndex);
        OFF(SearchIndex, m_target_column);
        OFF(SearchIndex, m_root_array);
        OFF(InternalFindResult, payload);
        OFF(InternalFindResult, start_ndx);
        OFF(InternalFindResult, end_ndx);
        std::printf("pub const ParentNode_has_search_index_VSLOT: usize = %zu;\n", slot(&ParentNode::has_search_index));
        std::printf("pub const ParentNode_index_based_keys_VSLOT: usize = %zu;\n", slot(&ParentNode::index_based_keys));
        std::printf("pub const ParentNode_init_VSLOT: usize = %zu;\n", slot(&ParentNode::init));
        std::printf("pub const ParentNode_collect_dependencies_VSLOT: usize = %zu;\n",
                    slot(&ParentNode::collect_dependencies));
        std::printf("pub const ParentNode_find_first_local_VSLOT: usize = %zu;\n", slot(&ParentNode::find_first_local));
        std::printf("pub const ParentNode_find_all_local_VSLOT: usize = %zu;\n", slot(&ParentNode::find_all_local));
        std::printf("pub const ParentNode_aggregate_local_VSLOT: usize = %zu;\n", slot(&ParentNode::aggregate_local));
        std::printf("pub const ParentNode_validate_VSLOT: usize = %zu;\n", slot(&ParentNode::validate));
        std::printf("pub const ParentNode_clone_VSLOT: usize = %zu;\n", slot(&ParentNode::clone));
        std::printf("pub const ParentNode_describe_VSLOT: usize = %zu;\n", slot(&ParentNode::describe));
        std::printf("pub const ParentNode_describe_condition_VSLOT: usize = %zu;\n",
                    slot(&ParentNode::describe_condition));
        std::printf("pub const ParentNode_describe_expression_VSLOT: usize = %zu;\n",
                    slot(&ParentNode::describe_expression));
        std::printf("pub const ParentNode_table_changed_VSLOT: usize = %zu;\n", slot(&ParentNode::table_changed));
        std::printf("pub const ParentNode_cluster_changed_VSLOT: usize = %zu;\n", slot(&ParentNode::cluster_changed));
        std::printf("pub const ParentNode_do_consume_condition_VSLOT: usize = %zu;\n",
                    slot(&ParentNode::do_consume_condition));
        std::printf("pub const StringNodeBase_clear_leaf_state_VSLOT: usize = %zu;\n",
                    slot(&StringNodeBase::clear_leaf_state));
        std::printf("pub const StringNodeEqualBase_search_index_init_VSLOT: usize = %zu;\n",
                    slot(&StringNodeEqualBase::_search_index_init));
        std::printf("pub const StringNodeEqualBase_find_first_local_impl_VSLOT: usize = %zu;\n",
                    slot(&StringNodeEqualBase::_find_first_local));
        OFF(QueryStateBase, m_source_column);
        std::printf("pub const Expression_init_VSLOT: usize = %zu;\n", slot(&Expression::init));
        std::printf("pub const Expression_find_first_VSLOT: usize = %zu;\n", slot(&Expression::find_first));
        std::printf("pub const Expression_set_base_table_VSLOT: usize = %zu;\n", slot(&Expression::set_base_table));
        std::printf("pub const Expression_set_cluster_VSLOT: usize = %zu;\n", slot(&Expression::set_cluster));
        std::printf("pub const Expression_description_VSLOT: usize = %zu;\n", slot(&Expression::description));
        std::printf("pub const Expression_collect_dependencies_VSLOT: usize = %zu;\n",
                    slot(&Expression::collect_dependencies));
        std::printf("pub const Expression_clone_VSLOT: usize = %zu;\n", slot(&Expression::clone));
        std::printf("pub const SearchIndex_find_all_VSLOT: usize = %zu;\n", slot(&SearchIndex::find_all));
        std::printf("pub const SearchIndex_find_all_no_copy_VSLOT: usize = %zu;\n",
                    slot(&SearchIndex::find_all_no_copy));
    }
    {
        // query.cpp node templates (unit 102). Template names go through
        // aliases so the macros can stringize them.
        using IntNodeBaseInt = IntegerNodeBase<ArrayInteger>;
        using IntNodeBaseNull = IntegerNodeBase<ArrayIntNull>;
        using IntNodeEqInt = IntegerNode<ArrayInteger, Equal>;
        using IntNodeEqNull = IntegerNode<ArrayIntNull, Equal>;
        using IntNodeNeInt = IntegerNode<ArrayInteger, NotEqual>;
        using BetweenInt = BetweenNode<ArrayInteger>;
        using BetweenNull = BetweenNode<ArrayIntNull>;
        using BetweenTs = BetweenNode<ArrayTimestamp>;
        using FloatNode = FloatDoubleNode<BasicArray<float>, Equal>;
        using DoubleNode = FloatDoubleNode<BasicArray<double>, Equal>;
        using BinNode = BinaryNode<Equal>;
        using BoolNodeEq = BoolNode<Equal>;
        using TsNodeEq = TimestampNode<Equal>;
        using DecNodeEq = DecimalNode<Equal>;
        using OidBase = FixedBytesNodeBase<ObjectId, ArrayObjectIdNull>;
        using UuidBase = FixedBytesNodeBase<UUID, ArrayUUIDNull>;
        using OidNodeEq = FixedBytesNode<Equal, ObjectId, ArrayObjectIdNull>;
        using UuidNodeEq = FixedBytesNode<Equal, UUID, ArrayUUIDNull>;
        using OidNodeNe = FixedBytesNode<NotEqual, ObjectId, ArrayObjectIdNull>;
        using StrNodeBegins = StringNode<BeginsWith>;
        using StrNodeContains = StringNode<Contains>;
        using StrNodeContainsIns = StringNode<ContainsIns>;
        using MixedNodeGreater = MixedNode<Greater>;
        using LinksToEq = LinksToNode<Equal>;
        using BasicArrayFloat = BasicArray<float>;
        using BasicArrayDouble = BasicArray<double>;
        using SetInt = std::unordered_set<int64_t>;
        using SetOptInt = std::unordered_set<std::optional<int64_t>>;
        using SetOptOid = std::unordered_set<std::optional<ObjectId>>;
        using SetOptUuid = std::unordered_set<std::optional<UUID>>;
        SZ(IntNodeBaseInt);
        OFF(IntNodeBaseInt, m_value);
        OFF(IntNodeBaseInt, m_leaf);
        SZ(IntNodeBaseNull);
        OFF(IntNodeBaseNull, m_value);
        OFF(IntNodeBaseNull, m_leaf);
        SZ(IntNodeEqInt);
        OFF(IntNodeEqInt, m_needles);
        OFF(IntNodeEqInt, m_nb_needles);
        OFF(IntNodeEqInt, m_index_evaluator);
        SZ(IntNodeEqNull);
        OFF(IntNodeEqNull, m_needles);
        OFF(IntNodeEqNull, m_nb_needles);
        OFF(IntNodeEqNull, m_index_evaluator);
        SZ(IntNodeNeInt);
        SZ(BetweenInt);
        OFF(BetweenInt, m_from);
        OFF(BetweenInt, m_to);
        OFF(BetweenInt, m_leaf);
        SZ(BetweenNull);
        OFF(BetweenNull, m_from);
        OFF(BetweenNull, m_to);
        OFF(BetweenNull, m_leaf);
        SZ(BetweenTs);
        OFF(BetweenTs, m_from);
        OFF(BetweenTs, m_to);
        OFF(BetweenTs, m_leaf);
        SZ(FloatNode);
        OFF(FloatNode, m_value);
        OFF(FloatNode, m_leaf);
        SZ(DoubleNode);
        OFF(DoubleNode, m_value);
        OFF(DoubleNode, m_leaf);
        SZ(BinNode);
        OFF(BinNode, m_value);
        OFF(BinNode, m_leaf);
        SZ(BoolNodeEq);
        OFF(BoolNodeEq, m_value);
        OFF(BoolNodeEq, m_leaf);
        OFF(BoolNodeEq, m_index_evaluator);
        SZ(TimestampNodeBase);
        OFF(TimestampNodeBase, m_value);
        OFF(TimestampNodeBase, m_leaf);
        SZ(TsNodeEq);
        OFF(TsNodeEq, m_index_evaluator);
        SZ(DecimalNodeBase);
        OFF(DecimalNodeBase, m_value);
        OFF(DecimalNodeBase, m_leaf);
        SZ(DecNodeEq);
        SZ(OidBase);
        OFF(OidBase, m_value);
        OFF(OidBase, m_leaf);
        OFF(OidBase, m_value_is_null);
        SZ(UuidBase);
        OFF(UuidBase, m_value);
        OFF(UuidBase, m_leaf);
        OFF(UuidBase, m_value_is_null);
        SZ(OidNodeEq);
        OFF(OidNodeEq, m_optional_value);
        OFF(OidNodeEq, m_index_evaluator);
        OFF(OidNodeEq, m_needles);
        OFF(OidNodeEq, m_nb_needles);
        SZ(UuidNodeEq);
        OFF(UuidNodeEq, m_optional_value);
        OFF(UuidNodeEq, m_index_evaluator);
        OFF(UuidNodeEq, m_needles);
        OFF(UuidNodeEq, m_nb_needles);
        SZ(OidNodeNe);
        SZ(StrNodeBegins);
        OFF(StrNodeBegins, m_ucase);
        OFF(StrNodeBegins, m_lcase);
        SZ(StrNodeContains);
        OFF(StrNodeContains, m_charmap);
        SZ(StrNodeContainsIns);
        OFF(StrNodeContainsIns, m_charmap);
        OFF(StrNodeContainsIns, m_ucase);
        OFF(StrNodeContainsIns, m_lcase);
        SZ(MixedNodeGreater);
        SZ(LinksToEq);
        SZ(OrNode);
        OFF(OrNode, m_conditions);
        OFF(OrNode, m_start);
        OFF(OrNode, m_last);
        OFF(OrNode, m_was_match);
        SZ(BasicArrayFloat);
        SZ(BasicArrayDouble);
        SZ(ArrayBoolNull);
        SZ(ArrayBool);
        SZ(ArrayKey);
        SZ(ArrayList);
        SZ(SetInt);
        SZ(SetOptInt);
        SZ(SetOptOid);
        SZ(SetOptUuid);
    }
    return 0;
}
