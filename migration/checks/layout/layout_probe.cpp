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

#define OFF(T, m) std::printf("pub const %s: usize = %zu;\n", #T "_" #m, offsetof(T, m))
#define SZ(T) std::printf("pub const %s_SIZE: usize = %zu;\n", #T, sizeof(T))

// Vtable symbols (COMDAT; this TU emits its own copies, merged at link).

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

    // function: an Itanium pointer-to-virtual-member holds 1 + that offset.
    OFF(Allocator, m_is_read_only);
    SZ(Allocator);
    OFF(Allocator, m_ref_translation_ptr);
    OFF(Allocator, m_content_versioning_counter);
    OFF(Allocator, m_storage_versioning_counter);
    OFF(Allocator, m_instance_versioning_counter);
    std::printf("pub const Allocator_section_shift: usize = %d;\n", Allocator::section_shift);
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
    // start of its class's _ZTV symbol, read off a constructed object.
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
    OFF(Mixed, int_val);
    OFF(Mixed, string_val);
    OFF(Mixed, link_val);
    {
        auto pmf = &ArrayParent::update_child_ref;
        std::uintptr_t words[2];
        std::memcpy(words, &pmf, sizeof(words));
        std::printf("pub const ArrayParent_update_child_ref_VSLOT: usize = %zu;\n", size_t(words[0] - 1));
    }
    {
        ArrayMixed am(Allocator::get_default());
        const Array* arr0 = &am;
        const size_t ab = size_t(reinterpret_cast<const char*>(arr0) - reinterpret_cast<const char*>(&am));
        std::printf("pub const ArrayMixed_ARRAY_BASE: usize = %zu;\n", ab);
    }

    // ArrayBigBlobs::find_all → IntegerColumn::add (inline BPlusTree<int64_t>::insert)
    OFF(BPlusTreeBase, m_size);

    // ArrayBinary (placement-new ArraySmallBlobs / ArrayBigBlobs in m_storage)
    SZ(ArrayBinary);
    OFF(ArrayBinary, m_alloc);
    OFF(ArrayBinary, m_arr);
    OFF(ArrayBinary, m_storage);
    OFF(ArrayBinary, m_is_big);
    SZ(ArrayBigBlobs);
    OFF(ArrayBigBlobs, m_nullable);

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
    SZ(ClusterNodeState);
    OFF(ClusterNodeState, mem);
    OFF(ClusterNodeState, index);
    SZ(ClusterNodeIteratorState);
    OFF(ClusterNodeIteratorState, m_key_offset);
    OFF(ClusterNodeIteratorState, m_current_index);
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
    std::printf("pub const Table_max_column_name_length: usize = %zu;\n", size_t(Table::max_column_name_length));
    std::printf("pub const ErrorCodes_InvalidName: i32 = %d;\n", int(ErrorCodes::InvalidName));
    std::printf("pub const ErrorCodes_MalformedJson: i32 = %d;\n", int(ErrorCodes::MalformedJson));
    SZ(InvalidArgument);

    // TableRef / ConstTableRef
    SZ(TableRef);
    OFF(ConstTableRef, m_table);
    OFF(ConstTableRef, m_instance_version);
    std::printf("pub const ErrorCodes_InvalidTableRef: i32 = %d;\n", int(ErrorCodes::InvalidTableRef));

    // The constants of Array.
    {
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
        std::ostringstream os;
        OutputStream out(os);
    }
    {
        // query_value.cpp
        SZ(TypeOfValue);
        using QPInvalidQueryArgError = query_parser::InvalidQueryArgError;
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
        SZ(StableIndex);
        OFF(StableIndex, m_salt);
        std::printf("pub const Instruction_SelectTable: i64 = %d;\n", int(_impl::instr_SelectTable));
        std::printf("pub const Instruction_SelectCollection: i64 = %d;\n", int(_impl::instr_SelectCollection));
        std::printf("pub const Instruction_SelectCollectionByPath: i64 = %d;\n",
                    int(_impl::instr_SelectCollectionByPath));
    }
    {
        // util/to_string.cpp: Printable and the std streams it formats into
        using util::Printable;
        SZ(Printable);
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
        std::ostringstream os;
        std::printf("pub const StdOstringstream_SIZE: usize = %zu;\n", sizeof(os));
        std::printf("pub const StdOstringstream_ostream: usize = %zu;\n",
                    size_t(reinterpret_cast<char*>(static_cast<std::ostream*>(&os)) - reinterpret_cast<char*>(&os)));
        // ios_base::_M_exception: set a distinctive mask and find it.
        std::ios* ios = &os;
        ios->exceptions(std::ios_base::failbit | std::ios_base::badbit);
        ios->exceptions(std::ios_base::eofbit | std::ios_base::badbit);
        ios->exceptions(std::ios_base::goodbit);
        ios->setstate(std::ios_base::eofbit);
        ios->clear();
        ios->width(12345);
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
        using StatusErrorInfo = Status::ErrorInfo;
        SZ(StatusErrorInfo);
        OFF(StatusErrorInfo, m_refs);
        OFF(StatusErrorInfo, m_reason);
        std::printf("pub const ErrorCodes_SystemError: i32 = %d;\n", int(ErrorCodes::SystemError));
        std::printf("pub const ErrorCodes_AddressSpaceExhausted: i32 = %d;\n", int(ErrorCodes::AddressSpaceExhausted));
        {
            std::system_error se(7, std::generic_category(), "x");
        }
        {
            auto pm = &std::error_category::message;
            size_t w;
            std::memcpy(&w, &pm, sizeof(w));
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
                std::printf("pub const Backtrace_SIZE: usize = %zu;\n", sizeof(util::Backtrace));
            }
        };
        BadAllocProbe probe;
        probe.print();
        // Both vptrs of a constructed util::bad_alloc, as byte offsets into its vtable.
        util::bad_alloc ba;
        const char* vp0;
        const char* vp1;
        const util::detail::ExceptionWithBacktraceBase& bb = ba;
        std::memcpy(&vp0, &ba, sizeof(vp0));
        std::memcpy(&vp1, &bb, sizeof(vp1));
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
        std::printf("pub const Group_s_hist_type_ndx: usize = %zu;\n", Group::s_hist_type_ndx);
        std::printf("pub const Group_s_hist_ref_ndx: usize = %zu;\n", Group::s_hist_ref_ndx);
        {
        }
        // db.cpp
        {
            using RLI = DB::ReadLockInfo;
            SZ(RLI);
            OFF(RLI, m_version);
            OFF(RLI, m_reader_idx);
            OFF(RLI, m_top_ref);
            OFF(RLI, m_file_size);
            OFF(RLI, m_type);
        }
        {
            using IpcMutexShared = util::InterprocessMutex::SharedPart;
            using IpcCondVarShared = util::InterprocessCondVar::SharedPart;
            SZ(IpcMutexShared);
            SZ(IpcCondVarShared);
        }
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
        using util::AppendToFileLogger;
        using util::Logger;
        using util::LogCategory;
        using util::StreamLogger;
        using FileStreambuf = util::File::Streambuf;
        std::printf("pub const LogLevel_info: i32 = %d;\n", int(Logger::Level::info));
        std::printf("pub const LogLevel_error: i32 = %d;\n", int(Logger::Level::error));
        std::printf("pub const File_mode_Append: i32 = %d;\n", int(util::File::mode_Append));
        std::printf("pub const File_mode_Read: i32 = %d;\n", int(util::File::mode_Read));
        std::printf("pub const UtilFile_SIZE: usize = %zu;\n", sizeof(util::File));
        std::printf("pub const StdTm_SIZE: usize = %zu;\n", sizeof(std::tm));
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
        }
    }
    {
        // util/time.cpp throws util::invalid_argument
        // (ExceptionWithBacktrace<std::invalid_argument>).
        struct InvalidArgProbe : util::invalid_argument {
            using util::invalid_argument::invalid_argument;
            void print() const
            {
            }
        };
        InvalidArgProbe probe("x");
        probe.print();
        util::invalid_argument ia("x");
        const char* vp0;
        const char* vp1;
        const util::detail::ExceptionWithBacktraceBase& bb = ia;
        std::memcpy(&vp0, &ia, sizeof(vp0));
        std::memcpy(&vp1, &bb, sizeof(vp1));
    }
    {
        // util/fifo_helper.cpp
        std::printf("pub const ErrorCodes_FileAlreadyExists: i32 = %d;\n", int(ErrorCodes::FileAlreadyExists));
        std::printf("pub const StructStat_SIZE: usize = %zu;\n", sizeof(struct stat));
        std::printf("pub const StructStat_st_mode: usize = %zu;\n", offsetof(struct stat, st_mode));
        std::printf("pub const S_IFMT: u32 = %u;\npub const S_IFIFO: u32 = %u;\n", unsigned(S_IFMT), unsigned(S_IFIFO));
        std::printf("pub const EEXIST: i32 = %d;\npub const ENOSYS: i32 = %d;\n", EEXIST, ENOSYS);
    }
    {
        // util/sha_crypto.cpp throws util::runtime_error
        // (ExceptionWithBacktrace<std::runtime_error>).
        struct RuntimeErrorProbe : util::runtime_error {
            using util::runtime_error::runtime_error;
            void print() const
            {
            }
        };
        RuntimeErrorProbe probe("x");
        probe.print();
        util::runtime_error re("x");
        const char* vp0;
        const char* vp1;
        const util::detail::ExceptionWithBacktraceBase& bb = re;
        std::memcpy(&vp0, &re, sizeof(vp0));
        std::memcpy(&vp1, &bb, sizeof(vp1));
    }
    {
        // global_key.cpp: operator<< inlines setw / right / setfill / hex,
        // and basic_ios::fill's first-use widen(' ').
        struct IosPeek : std::basic_ios<char> {
            void print()
            {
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
        std::printf("pub const GlobalKey_SIZE: usize = %zu;\n", sizeof(GlobalKey));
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
        TokenInfo ti;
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
        std::printf("pub const RbNode_value: usize = %zu;\n", sizeof(std::_Rb_tree_node_base));
        using MapNode = std::_Rb_tree_node<TokenInfoMap::value_type>;
        // util/enum.cpp: EnumMapper's two maps and their node types.
        using EM = realm::_impl::EnumMapper;
        using IntStr = std::map<int, std::string>::value_type;
        using StrInt = std::map<std::string, int>::value_type;
        using IntStrNode = std::_Rb_tree_node<IntStr>;
        using StrIntNode = std::_Rb_tree_node<StrInt>;
        // util/timestamp_formatter.cpp: the formatter and its in-place
        // MemoryOutputStream (ostream vptr, streambuf member, virtual basic_ios).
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
            std::printf("pub const OptionalUri_payload: usize = %zu;\n",
                        size_t(reinterpret_cast<unsigned char*>(&**opt) - obuf));
            std::printf("pub const OptionalUri_engaged: usize = %zu;\n", engaged);
            opt->~OptUri();
        }
    }
    {
        // replication.cpp: the selection state, the inline Table/CollectionBase
        // accessors it uses (get_column_name, is_embedded, get_owner_key,
        // get_table), the virtual slots it calls, and the encoder instructions.
        std::printf("pub const Table_Type_Embedded: u8 = %d;\n", int(Table::Type::Embedded));
        {
        }
        {
        }
        std::printf("pub const Logger_max_width_of_value: usize = %zu;\n", size_t(util::Logger::max_width_of_value));
        SZ(PathElement);
        OFF(PathElement, int_val);
        OFF(PathElement, string_val);
        OFF(PathElement, m_type);
        std::printf("pub const PathElement_Type_column: i32 = %d;\n", int(PathElement::Type::column));
        std::printf("pub const PathElement_Type_key: i32 = %d;\n", int(PathElement::Type::key));
        OFF(StableIndex, m_is_column);
        OFF(StableIndex, m_col_index);
        std::printf("pub const ColAttr_Collection: u32 = %d;\n", int(col_attr_Collection));
        std::printf("pub const Mixed_TYPE_LINK: u32 = %d;\n", int(type_Link) + 1);
        using namespace _impl;
        std::printf("pub const Instruction_InsertGroupLevelTable: i64 = %d;\n", int(instr_InsertGroupLevelTable));
        std::printf("pub const Instruction_EraseGroupLevelTable: i64 = %d;\n", int(instr_EraseGroupLevelTable));
        std::printf("pub const Instruction_RenameGroupLevelTable: i64 = %d;\n", int(instr_RenameGroupLevelTable));
        std::printf("pub const Instruction_CreateObject: i64 = %d;\n", int(instr_CreateObject));
        std::printf("pub const Instruction_RemoveObject: i64 = %d;\n", int(instr_RemoveObject));
        std::printf("pub const Instruction_Set: i64 = %d;\n", int(instr_Set));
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
        OFF(LinkMap, m_link_column_keys);
        OFF(LinkMap, m_tables);
        SZ(WrappedAllocator);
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
        using BacklinkOrigin = Table::BacklinkOrigin;
        BacklinkOrigin bo{std::pair<ConstTableRef, ColKey>{ConstTableRef(), ColKey(77)}};
    }
    {
        using DictionaryInsertResult = std::pair<Dictionary::Iterator, bool>;
        {
            // group_writer.cpp (unit 83)
            std::printf("pub const GroupWriter_FreeSpaceEntry_SIZE: usize = %zu;\n", sizeof(GroupWriter::FreeSpaceEntry));
            std::printf("pub const GroupWriter_FreeSpaceEntry_ref: usize = %zu;\n", offsetof(GroupWriter::FreeSpaceEntry, ref));
            std::printf("pub const GroupWriter_FreeSpaceEntry_size: usize = %zu;\n", offsetof(GroupWriter::FreeSpaceEntry, size));
            std::printf("pub const GroupWriter_FreeSpaceEntry_released_at_version: usize = %zu;\n",
                        offsetof(GroupWriter::FreeSpaceEntry, released_at_version));
            std::printf("pub const WriteWindowMgr_num_map_windows: usize = %d;\n", WriteWindowMgr::num_map_windows);
            SZ(VersionInfo);
            OFF(VersionInfo, top_ref);
            OFF(VersionInfo, logical_file_size);
            OFF(VersionInfo, reachable_blocks);
            std::printf("pub const RbNodeVersionInfo_SIZE: usize = %zu;\n",
                        sizeof(std::_Rb_tree_node<std::pair<const uint64_t, VersionInfo>>));
            std::printf("pub const FileMapChar_SIZE: usize = %zu;\n", sizeof(util::File::Map<char>));
            std::printf("pub const Group_s_table_name_ndx: usize = %zu;\n", Group::s_table_name_ndx);
            std::printf("pub const Group_s_table_refs_ndx: usize = %zu;\n", Group::s_table_refs_ndx);
            std::printf("pub const Group_s_file_size_ndx: usize = %zu;\n", Group::s_file_size_ndx);
            std::printf("pub const Group_s_free_pos_ndx: usize = %zu;\n", Group::s_free_pos_ndx);
            std::printf("pub const Group_s_free_size_ndx: usize = %zu;\n", Group::s_free_size_ndx);
            std::printf("pub const Group_s_free_version_ndx: usize = %zu;\n", Group::s_free_version_ndx);
            std::printf("pub const Group_s_version_ndx: usize = %zu;\n", Group::s_version_ndx);
            std::printf("pub const Group_s_evacuation_point_ndx: usize = %zu;\n", Group::s_evacuation_point_ndx);
            std::printf("pub const SlabAlloc_attach_Heap: i32 = %d;\n", int(SlabAlloc::attach_Heap));
            std::printf("pub const SlabAlloc_attach_SharedFile: i32 = %d;\n", int(SlabAlloc::attach_SharedFile));
            std::printf("pub const SlabAlloc_flags_SelectBit: u8 = %d;\n", int(SlabAlloc::flags_SelectBit));
            std::printf("pub const SlabAlloc_Header_SIZE: usize = %zu;\n", sizeof(SlabAlloc::Header));
            std::printf("pub const SlabAlloc_Header_m_top_ref: usize = %zu;\n", offsetof(SlabAlloc::Header, m_top_ref));
            std::printf("pub const SlabAlloc_Header_m_file_format: usize = %zu;\n",
                        offsetof(SlabAlloc::Header, m_file_format));
            std::printf("pub const SlabAlloc_Header_m_flags: usize = %zu;\n", offsetof(SlabAlloc::Header, m_flags));
            // unit 84: alloc_slab.cpp
            std::printf("pub const SlabAlloc_attach_None: i32 = %d;\n", int(SlabAlloc::attach_None));
            std::printf("pub const SlabAlloc_attach_OwnedBuffer: i32 = %d;\n", int(SlabAlloc::attach_OwnedBuffer));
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
            // unit 85: group.cpp
            {
                using ClusterTreeIterator = ClusterTree::Iterator;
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
            OFF(Allocator, m_debug_watch);
            OFF(WrappedAllocator, m_alloc);
            std::printf("pub const Table_cookie_removed: u64 = %llu;\n", (unsigned long long)Table::cookie_removed);
            std::printf("pub const Table_cookie_transaction_ended: u64 = %llu;\n", (unsigned long long)Table::cookie_transaction_ended);
        }
        {
        }
        std::printf("pub const Mixed_TYPE_TYPEDLINK: u32 = %d;\n", int(type_TypedLink) + 1);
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
        // The descriptors of a table_view.cpp view.
        SZ(Query);
        using IndexPair = BaseDescriptor::IndexPair;
        using Sorter = BaseDescriptor::Sorter;
        using SortColumn = BaseDescriptor::Sorter::SortColumn;
        SZ(ExtendedColumnKey);
        OFF(ExtendedColumnKey, m_index);
        std::printf("pub const PayloadPolicy_Stay: i32 = %d;\n", int(PayloadPolicy::Stay));
        std::printf("pub const PayloadPolicy_Move: i32 = %d;\n", int(PayloadPolicy::Move));
        std::printf("pub const PayloadPolicy_Copy: i32 = %d;\n", int(PayloadPolicy::Copy));
        {
            // Transaction::get_version_of_current_transaction() is inline: read
            // it from a buffer whose word i holds i.
            alignas(Transaction) static std::uint64_t tw[sizeof(Transaction) / 8];
            for (size_t i = 0; i < sizeof(tw) / 8; ++i)
                tw[i] = i;
        }
        {
            unsigned long long mask = 0;
            for (auto a : {col_attr_List, col_attr_Set, col_attr_Dictionary}) {
                ColumnAttrMask m;
                m.set(a);
                mask |= ColKey(ColKey::Idx{0}, col_type_Int, m, 0).value;
            }
            std::printf("pub const ColKey_collection_mask: u64 = %llu;\n", mask);
        }
        std::printf("pub const PathElement_Type_all: i32 = %d;\n", int(PathElement::Type::all));
    }
    {
        // util/logger.cpp: LogCategory and the Logger subclasses it defines.
        using namespace realm::util;
        std::printf("pub const StdMutex_SIZE: usize = %zu;\n", sizeof(std::mutex));
        using SpInplaceStderr = std::_Sp_counted_ptr_inplace<StderrLogger, std::allocator<void>, __gnu_cxx::_S_atomic>;
    }
    {
        // set.cpp: Set<T>/LnkSet member offsets and the virtual slots it calls.
        using SetImpl = CollectionBaseImpl<SetBase>;
        {
        }
        {
        }
        // unit 85: group.cpp
        std::printf("pub const JSONOutputMode_xjson_plus: i32 = %d;\n", int(output_mode_xjson_plus));
        std::printf("pub const CascadeState_Mode_All: i32 = %d;\n", int(CascadeState::Mode::All));
        std::printf("pub const CascadeState_Mode_Strong: i32 = %d;\n", int(CascadeState::Mode::Strong));
        using BTM = BPlusTree<Mixed>;
        using BTL = BPlusTree<ObjLink>;
        {
        }
        {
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
            std::printf("pub const ColKey_null_value: i64 = %lld;\n", (long long)ColKey::null_value);
            using BTS = BPlusTree<StringData>;
            using BTK = BPlusTree<ObjKey>;
            std::printf("pub const BPlusTreeString_SIZE: usize = %zu;\n", sizeof(BTS));
            std::printf("pub const BPlusTreeMixed_SIZE: usize = %zu;\n", sizeof(BTM));
            {
            }
            {
            }
        }
    }
    {
        // index_string.cpp
        SZ(IndexArray);
        SZ(InternalFindResult);
        SZ(ClusterColumn);
        OFF(ClusterColumn, m_cluster_tree);
        OFF(ClusterColumn, m_column_key);
        OFF(ClusterColumn, m_tokenize);
        OFF(ClusterColumn, m_full_word);
        using LstString = Lst<StringData>;
        std::printf("pub const RbTree_SIZE: usize = %zu;\n", sizeof(std::set<int64_t>));
    }
    {
        // object_converter.cpp (unit 91)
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
        OFF(EmbeddedToCheck, embedded_in_dst);
        SZ(EmbeddedObjectConverter);
        SZ(IROC);
        OFF(IROC, m_columns_cache);
        using ConverterPair = std::pair<TableKey, IROC>;
        SZ(ConverterPair);
        std::printf("pub const ConverterPair_second: usize = %zu;\n", offsetof(ConverterPair, second));
        using LstMixed = Lst<Mixed>;
        using LstObjKey = Lst<ObjKey>;
        using DictIter = Dictionary::Iterator;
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
        // dictionary.cpp (unit 94). Dictionary is CollectionBaseImpl<DictionaryBase>
        // (CollectionBase vptr, ArrayParent, then the CollectionBaseImpl members)
        // followed by the CollectionParent base and Dictionary's own members.
        SZ(FullPath);
        OFF(FullPath, top_objkey);
        OFF(FullPath, path_from_top);
        using DictIter = Dictionary::Iterator;
        using DictPair = std::pair<Dictionary::Iterator, bool>;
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
        SZ(QueryValue);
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
        std::printf("pub const Expression_init_VSLOT: usize = %zu;\n", slot(&Expression::init));
        std::printf("pub const Expression_find_first_VSLOT: usize = %zu;\n", slot(&Expression::find_first));
        std::printf("pub const Expression_set_base_table_VSLOT: usize = %zu;\n", slot(&Expression::set_base_table));
        std::printf("pub const Expression_set_cluster_VSLOT: usize = %zu;\n", slot(&Expression::set_cluster));
        std::printf("pub const Expression_description_VSLOT: usize = %zu;\n", slot(&Expression::description));
        std::printf("pub const Expression_collect_dependencies_VSLOT: usize = %zu;\n",
                    slot(&Expression::collect_dependencies));
        std::printf("pub const Expression_clone_VSLOT: usize = %zu;\n", slot(&Expression::clone));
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
        SZ(ArrayKey);
        SZ(SetInt);
        SZ(SetOptOid);
    }
    return 0;
}
