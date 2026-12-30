// Drives the storage of large tables and collections through the public C API only.
//
//   storage_probe run <seed> <operations> <new.realm>   random operations, prints the outcome of each
//   storage_probe dump <file.realm>                     prints the whole content of a file
//
// The other probes test what each function does, mostly with few values. This one makes tables, trees and texts so large
// that they need several nodes, and all widths of elements. It keeps old versions while the file changes, and compacts,
// copies, encrypts and reopens the file. It prints hashes of the content, because there is too much to print. One step
// is worth 5 operations. For how it is used see `api-check` in the Makefile.

#include "probe.hpp"

#include <sys/stat.h>

namespace {

struct Column {
    std::string name;
    realm_property_type_e type;
    int flags;
};

/// What the values of one bulk change are like: how wide the numbers are, and how long the texts.
struct Style {
    int bits;
    size_t length;
    size_t different;
    bool nulls;
};

struct Hash {
    uint64_t value = 14695981039346656037u;

    void bytes(const void* data, size_t size)
    {
        auto bytes = static_cast<const unsigned char*>(data);
        for (size_t i = 0; i < size; ++i)
            value = (value ^ bytes[i]) * 1099511628211u;
    }

    void number(uint64_t n)
    {
        value = (value ^ n) * 1099511628211u;
        value ^= value >> 29;
    }

    void add(const realm_value_t& v)
    {
        number(uint64_t(v.type));
        switch (v.type) {
            case RLM_TYPE_INT:
                return number(uint64_t(v.integer));
            case RLM_TYPE_BOOL:
                return number(v.boolean);
            case RLM_TYPE_STRING:
                number(v.string.size);
                return bytes(v.string.data, v.string.size);
            case RLM_TYPE_BINARY:
                number(v.binary.size);
                return bytes(v.binary.data, v.binary.size);
            case RLM_TYPE_TIMESTAMP:
                number(uint64_t(v.timestamp.seconds));
                return number(uint64_t(v.timestamp.nanoseconds));
            case RLM_TYPE_FLOAT:
                return bytes(&v.fnum, sizeof v.fnum);
            case RLM_TYPE_DOUBLE:
                return bytes(&v.dnum, sizeof v.dnum);
            case RLM_TYPE_DECIMAL128:
                return bytes(&v.decimal128, sizeof v.decimal128);
            case RLM_TYPE_OBJECT_ID:
                return bytes(&v.object_id, sizeof v.object_id);
            case RLM_TYPE_UUID:
                return bytes(&v.uuid, sizeof v.uuid);
            case RLM_TYPE_LINK:
                number(v.link.target_table);
                return number(uint64_t(v.link.target));
            default:
                return;
        }
    }
};

constexpr const char* TABLE = "T";
constexpr const char* HOLDER = "C";
/// Has so many small objects in some runs that its tree gets a third level.
constexpr const char* SMALL = "S";

/// A nullable, a plain, and where possible an indexed column of each type.
std::vector<Column> make_columns()
{
    std::vector<Column> columns{{"_id", RLM_PROPERTY_TYPE_INT, RLM_PROPERTY_PRIMARY_KEY}};
    for (auto& kind : KINDS) {
        std::string name = kind.name;
        bool must_be_null = kind.type == RLM_PROPERTY_TYPE_MIXED || kind.type == RLM_PROPERTY_TYPE_OBJECT;
        if (!must_be_null)
            columns.push_back({name, kind.type, 0});
        columns.push_back({name + "_null", kind.type, RLM_PROPERTY_NULLABLE});
        switch (kind.type) {
            case RLM_PROPERTY_TYPE_INT:
            case RLM_PROPERTY_TYPE_BOOL:
            case RLM_PROPERTY_TYPE_STRING:
            case RLM_PROPERTY_TYPE_TIMESTAMP:
            case RLM_PROPERTY_TYPE_OBJECT_ID:
            case RLM_PROPERTY_TYPE_UUID:
            case RLM_PROPERTY_TYPE_MIXED:
                columns.push_back({name + "_index", kind.type, RLM_PROPERTY_NULLABLE | RLM_PROPERTY_INDEXED});
                break;
            default:
                break;
        }
    }
    columns.push_back({"text", RLM_PROPERTY_TYPE_STRING, RLM_PROPERTY_INDEXED});
    return columns;
}

struct Driver {
    Random random;
    std::string path;
    std::string file;
    std::vector<uint8_t> key;
    std::vector<Column> columns = make_columns();
    std::vector<Property> collections = make_properties();
    Ptr<realm_schema_t> schema;
    Ptr<realm_t> realm;
    struct Old {
        Ptr<realm_t> realm;
        uint64_t hash;
    };
    /// Realms at older versions, with the hash of what they had.
    std::vector<Old> olds;
    realm_class_key_t table = 0;
    realm_class_key_t holder = 0;
    std::vector<realm_property_key_t> keys;
    std::vector<realm_property_key_t> holder_keys;
    /// The texts of the last values.
    std::deque<std::string> texts;
    int64_t next_id = 0;

    Driver(uint64_t seed, const char* path)
        : random{seed}
        , path(path)
        , file(path)
    {
        // Encrypted files cannot be compared, so at the end this makes a copy that is not encrypted.
        if (random.one_in(4)) {
            file += ".encrypted";
            for (int i = 0; i < 64; ++i)
                key.push_back(uint8_t(random.next()));
        }
        // An empty file is not a file.
        realm_delete_files(path, nullptr);
        realm_delete_files(file.c_str(), nullptr);
        std::erase_if(collections, [](auto& p) {
            return p.collection == RLM_COLLECTION_TYPE_NONE || p.type == RLM_PROPERTY_TYPE_MIXED || p.target == std::string("E");
        });
        make_schema();
        open();
        check(realm_begin_write(realm.get()), "realm_begin_write");
        for (int64_t i = 0; i < 3; ++i) {
            realm_value_t id = integer(i);
            check(bool(own(realm_object_create_with_primary_key(realm.get(), holder, id))), "realm_object_create_with_primary_key");
        }
        check(realm_commit(realm.get()), "realm_commit");
    }

    void make_schema()
    {
        std::vector<realm_property_info_t> infos[2];
        for (auto& c : columns)
            infos[0].push_back({c.name.c_str(), "", c.type, RLM_COLLECTION_TYPE_NONE,
                                c.type == RLM_PROPERTY_TYPE_OBJECT ? TABLE : "", "", 0, c.flags});
        infos[1].push_back({"_id", "", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, "", "", 0, RLM_PROPERTY_PRIMARY_KEY});
        for (auto& p : collections)
            infos[1].push_back({p.name.c_str(), "", p.type, p.collection, p.type == RLM_PROPERTY_TYPE_OBJECT ? TABLE : "", "", 0, p.flags});
        const realm_property_info_t number{"n", "", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, "", "", 0, 0};
        const realm_class_info_t classes[] = {{TABLE, "_id", infos[0].size(), 0, 0, RLM_CLASS_NORMAL},
                                              {HOLDER, "_id", infos[1].size(), 0, 0, RLM_CLASS_NORMAL},
                                              {SMALL, "", 1, 0, 0, RLM_CLASS_NORMAL}};
        const realm_property_info_t* lists[] = {infos[0].data(), infos[1].data(), &number};
        schema = own(realm_schema_new(classes, 3, lists));
        check(bool(schema), "realm_schema_new");
    }

    Ptr<realm_config_t> config()
    {
        auto config = make_config(file.c_str(), RLM_SCHEMA_MODE_AUTOMATIC);
        realm_config_set_schema(config.get(), schema.get());
        realm_config_set_schema_version(config.get(), 1);
        if (!key.empty())
            check(realm_config_set_encryption_key(config.get(), key.data(), key.size()), "realm_config_set_encryption_key");
        return config;
    }

    void open()
    {
        auto config = this->config();
        if (random.one_in(3))
            realm_config_set_should_compact_on_launch_function(
                config.get(),
                [](realm_userdata_t, uint64_t total, uint64_t used) {
                    std::printf(" compact on launch %" PRIu64 " %" PRIu64, total, used);
                    return used * 2 < total;
                },
                nullptr, nullptr);
        realm = own(realm_open(config.get()));
        check(bool(realm), "realm_open");
        find_keys(TABLE, table, keys);
        find_keys(HOLDER, holder, holder_keys);
        holder_keys.erase(holder_keys.begin());
    }

    void find_keys(const char* name, realm_class_key_t& cls, std::vector<realm_property_key_t>& keys)
    {
        bool found = false;
        realm_class_info_t info{};
        check(realm_find_class(realm.get(), name, &found, &info) && found, "realm_find_class");
        cls = info.key;
        std::vector<realm_property_info_t> props(info.num_properties);
        check(realm_get_class_properties(realm.get(), cls, props.data(), props.size(), nullptr), "realm_get_class_properties");
        keys.clear();
        for (auto& p : props)
            keys.push_back(p.key);
    }

    void report(bool ok)
    {
        if (ok)
            std::printf(" ok");
        else
            print_error();
    }

    // ---- Values ----

    static realm_value_t integer(int64_t i)
    {
        realm_value_t v{};
        v.type = RLM_TYPE_INT;
        v.integer = i;
        return v;
    }

    Style style()
    {
        static const int bits[] = {0, 1, 2, 3, 4, 7, 8, 9, 15, 16, 17, 31, 32, 40, 63, 64};
        static const size_t lengths[] = {0, 1, 3, 4, 7, 8, 11, 15, 16, 31, 32, 63, 64, 70, 200, 3000};
        static const size_t different[] = {1, 2, 10, 300, 1000000};
        size_t length = lengths[random.below(random.one_in(3) ? std::size(lengths) : 12)];
        return {bits[random.below(std::size(bits))], length, different[random.below(std::size(different))], random.one_in(3)};
    }

    /// A number in the range of the style.
    int64_t number(const Style& s)
    {
        uint64_t n = s.different < 1000 ? Random{random.below(s.different)}.next() : random.next();
        if (s.bits == 64)
            return int64_t(n);
        return int64_t(n % (uint64_t(1) << s.bits)) - (random.one_in(5) && s.bits > 4 ? int64_t(1) << (s.bits - 1) : 0);
    }

    const std::string& text(const Style& s)
    {
        Random r{random.below(s.different) * 7919 + s.length};
        std::string text;
        size_t length = s.length == 0 ? 0 : r.below(s.length + 1);
        // Many have the same start, so that the index has to look at more than the first four bytes.
        for (size_t i = 0; i < length; ++i)
            text += i < 9 && s.length > 8 ? char('a' + i) : char('a' + r.below(26));
        if (r.one_in(50))
            text += '\0';
        if (texts.size() > 8)
            texts.pop_front();
        return texts.emplace_back(std::move(text));
    }

    realm_value_t value(realm_property_type_e type, bool nullable, const Style& s)
    {
        realm_value_t v{};
        if (nullable && s.nulls && random.one_in(3)) {
            v.type = RLM_TYPE_NULL;
            return v;
        }
        switch (type) {
            case RLM_PROPERTY_TYPE_INT:
                return integer(number(s));
            case RLM_PROPERTY_TYPE_BOOL:
                v.type = RLM_TYPE_BOOL;
                v.boolean = number(s) & 1;
                return v;
            case RLM_PROPERTY_TYPE_STRING: {
                auto& t = text(s);
                v.type = RLM_TYPE_STRING;
                v.string = {t.data(), t.size()};
                return v;
            }
            case RLM_PROPERTY_TYPE_BINARY: {
                auto& t = text(s);
                v.type = RLM_TYPE_BINARY;
                v.binary = {reinterpret_cast<const uint8_t*>(t.data()), t.size()};
                return v;
            }
            case RLM_PROPERTY_TYPE_TIMESTAMP: {
                int64_t seconds = number(s);
                int32_t nanoseconds = int32_t(random.below(s.nulls ? 1000000000 : 2));
                v.type = RLM_TYPE_TIMESTAMP;
                v.timestamp = {seconds, seconds < 0 ? -nanoseconds : nanoseconds};
                return v;
            }
            case RLM_PROPERTY_TYPE_FLOAT:
                v.type = RLM_TYPE_FLOAT;
                v.fnum = float(number(s)) / 4;
                return v;
            case RLM_PROPERTY_TYPE_DOUBLE:
                v.type = RLM_TYPE_DOUBLE;
                v.dnum = double(number(s)) / 8;
                return v;
            case RLM_PROPERTY_TYPE_DECIMAL128:
                v.type = RLM_TYPE_DECIMAL128;
                v.decimal128.w[0] = uint64_t(number(s));
                // The exponents that keep it in 4, 8 or 16 bytes.
                v.decimal128.w[1] = 0x3040000000000000u - (s.length > 60 ? random.below(200) << 49 : 0);
                return v;
            case RLM_PROPERTY_TYPE_OBJECT_ID: {
                Random r{uint64_t(number(s))};
                v.type = RLM_TYPE_OBJECT_ID;
                for (auto& b : v.object_id.bytes)
                    b = uint8_t(r.next());
                return v;
            }
            case RLM_PROPERTY_TYPE_UUID: {
                Random r{uint64_t(number(s))};
                v.type = RLM_TYPE_UUID;
                for (auto& b : v.uuid.bytes)
                    b = uint8_t(r.next());
                return v;
            }
            case RLM_PROPERTY_TYPE_OBJECT: {
                size_t count = objects();
                if (count == 0) {
                    v.type = RLM_TYPE_NULL;
                    return v;
                }
                auto object = this->object(std::min<size_t>(random.below(s.different), count - 1));
                v.type = RLM_TYPE_LINK;
                v.link = realm_object_as_link(object.get());
                return v;
            }
            default:
                // Without links: a link in a mixed value damages the memory in C++ when the object is deleted.
                return value(KINDS[random.below(10)].type, false, s);
        }
    }

    // ---- Content ----

    size_t objects()
    {
        size_t count = 0;
        check(realm_get_num_objects(realm.get(), table, &count), "realm_get_num_objects");
        return count;
    }

    Ptr<realm_object_t> object(size_t ndx)
    {
        auto all = own(realm_object_find_all(realm.get(), table));
        check(bool(all), "realm_object_find_all");
        auto object = own(realm_results_get_object(all.get(), ndx));
        check(bool(object), "realm_results_get_object");
        return object;
    }

    uint64_t hash(realm_t* realm)
    {
        Hash hash;
        for (auto [cls, keys] : {std::pair{table, &keys}, std::pair{holder, &holder_keys}}) {
            auto all = own(realm_object_find_all(realm, cls));
            check(bool(all), "realm_object_find_all");
            size_t count = 0;
            check(realm_results_count(all.get(), &count), "realm_results_count");
            hash.number(count);
            std::vector<realm_value_t> values(keys->size());
            for (size_t i = 0; i < count; ++i) {
                auto object = own(realm_results_get_object(all.get(), i));
                check(bool(object), "realm_results_get_object");
                hash.number(uint64_t(realm_object_get_key(object.get())));
                if (cls == table) {
                    check(realm_get_values(object.get(), keys->size(), keys->data(), values.data()), "realm_get_values");
                    for (auto& v : values)
                        hash.add(v);
                    continue;
                }
                for (size_t c = 0; c < keys->size(); ++c)
                    add_collection(hash, object.get(), (*keys)[c], collections[c].collection);
            }
        }
        return hash.value;
    }

    void add_collection(Hash& hash, realm_object_t* object, realm_property_key_t key, realm_collection_type_e type)
    {
        size_t size = 0;
        realm_value_t v{}, k{};
        if (type == RLM_COLLECTION_TYPE_LIST) {
            auto list = own(realm_get_list(object, key));
            check(realm_list_size(list.get(), &size), "realm_list_size");
            hash.number(size);
            for (size_t i = 0; i < size; ++i) {
                check(realm_list_get(list.get(), i, &v), "realm_list_get");
                hash.add(v);
            }
        }
        else if (type == RLM_COLLECTION_TYPE_SET) {
            auto set = own(realm_get_set(object, key));
            check(realm_set_size(set.get(), &size), "realm_set_size");
            hash.number(size);
            for (size_t i = 0; i < size; ++i) {
                check(realm_set_get(set.get(), i, &v), "realm_set_get");
                hash.add(v);
            }
        }
        else {
            auto dictionary = own(realm_get_dictionary(object, key));
            check(realm_dictionary_size(dictionary.get(), &size), "realm_dictionary_size");
            hash.number(size);
            for (size_t i = 0; i < size; ++i) {
                check(realm_dictionary_get(dictionary.get(), i, &k, &v), "realm_dictionary_get");
                hash.add(k);
                hash.add(v);
            }
        }
    }

    // ---- Changes ----

    /// Mostly some, sometimes so many that the nodes of a tree split.
    size_t many()
    {
        return 1 + random.below(random.one_in(8) ? 1500 : random.one_in(3) ? 200 : 12);
    }

    void create_objects()
    {
        size_t count = std::min<size_t>(many(), objects() > 3000 ? 5 : 600);
        bool from_front = random.one_in(4);
        std::vector<Style> styles;
        for (size_t c = 0; c < columns.size(); ++c)
            styles.push_back(style());
        size_t made = 0;
        for (size_t i = 0; i < count; ++i) {
            auto id = integer(from_front ? -next_id : random.one_in(6) ? number(styles[0]) : next_id);
            ++next_id;
            bool did_create = false;
            auto object = own(realm_object_get_or_create_with_primary_key(realm.get(), table, id, &did_create));
            check(bool(object), "realm_object_get_or_create_with_primary_key");
            made += did_create;
            // Some columns keep their default.
            for (size_t c = 1; c < columns.size(); ++c)
                if (styles[c].bits != 0)
                    set(object.get(), c, styles[c]);
        }
        std::printf(" create %zu", made);
    }

    void set(realm_object_t* object, size_t c, const Style& s)
    {
        auto type = columns[c].type;
        // C++ does not update the index if the old value equals the new one but has another type, such as 1 and 1.0. So
        // an index of mixed values gets only types whose values are never equal to those of another one here.
        static constexpr realm_property_type_e distinct[] = {
            RLM_PROPERTY_TYPE_INT,       RLM_PROPERTY_TYPE_STRING,    RLM_PROPERTY_TYPE_BOOL,
            RLM_PROPERTY_TYPE_TIMESTAMP, RLM_PROPERTY_TYPE_OBJECT_ID, RLM_PROPERTY_TYPE_UUID};
        if (type == RLM_PROPERTY_TYPE_MIXED && columns[c].flags & RLM_PROPERTY_INDEXED)
            type = distinct[random.below(std::size(distinct))];
        auto v = value(type, columns[c].flags & RLM_PROPERTY_NULLABLE, s);
        check(realm_set_value(object, keys[c], v, false), "realm_set_value");
    }

    void change_column()
    {
        size_t count = objects();
        if (count == 0)
            return;
        size_t c = 1 + random.below(columns.size() - 1);
        auto s = style();
        size_t n = std::min(many(), count), first = random.below(count - n + 1);
        auto all = own(realm_object_find_all(realm.get(), table));
        for (size_t i = first; i < first + n; ++i) {
            auto object = own(realm_results_get_object(all.get(), i));
            if (columns[c].type == RLM_PROPERTY_TYPE_INT && !(columns[c].flags & RLM_PROPERTY_NULLABLE) && random.one_in(4))
                check(realm_object_add_int(object.get(), keys[c], number(s) / 4), "realm_object_add_int");
            else
                set(object.get(), c, s);
        }
        std::printf(" change %s %zu at %zu", columns[c].name.c_str(), n, first);
    }

    void delete_objects()
    {
        size_t count = objects();
        if (count == 0)
            return;
        size_t n = random.one_in(20) ? count : std::min(many(), count);
        size_t first = random.below(count - n + 1);
        bool spread = random.one_in(2);
        for (size_t i = 0; i < n; ++i)
            check(realm_object_delete(object(spread ? random.below(count - i) : first).get()), "realm_object_delete");
        std::printf(" delete %zu at %zu", n, first);
    }

    void change_collection()
    {
        size_t c = random.below(collections.size());
        auto& p = collections[c];
        auto holder_object = own(realm_object_find_with_primary_key(realm.get(), holder, integer(int64_t(random.below(3))), nullptr));
        check(bool(holder_object), "realm_object_find_with_primary_key");
        auto s = style();
        size_t n = many(), size = 0, done = 0;
        bool nullable = p.flags & RLM_PROPERTY_NULLABLE, removes = random.one_in(3);
        std::printf(" %s", p.name.c_str());
        // A link that is not there cannot be put into a list or set.
        if (p.type == RLM_PROPERTY_TYPE_OBJECT && objects() == 0)
            return;
        if (p.collection == RLM_COLLECTION_TYPE_LIST) {
            auto list = own(realm_get_list(holder_object.get(), holder_keys[c]));
            check(realm_list_size(list.get(), &size), "realm_list_size");
            if (random.one_in(15)) {
                check(realm_list_clear(list.get()), "realm_list_clear");
                std::printf(" clear");
                return;
            }
            int what = int(random.below(4));
            size_t at = random.below(size + 1);
            for (size_t i = 0; i < n; ++i, ++done) {
                if (removes && size > 0) {
                    check(realm_list_erase(list.get(), std::min(at, --size)), "realm_list_erase");
                    continue;
                }
                if (what == 0 && size > 0) {
                    check(realm_list_set(list.get(), random.below(size), value(p.type, nullable, s)), "realm_list_set");
                    continue;
                }
                if (what == 1 && size > 1) {
                    check(realm_list_move(list.get(), random.below(size), random.below(size)), "realm_list_move");
                    continue;
                }
                if (removes)
                    break;
                size_t to = what == 2 ? random.below(size + 1) : at + i;
                check(realm_list_insert(list.get(), std::min(to, size++), value(p.type, nullable, s)), "realm_list_insert");
            }
        }
        else if (p.collection == RLM_COLLECTION_TYPE_SET) {
            auto set = own(realm_get_set(holder_object.get(), holder_keys[c]));
            if (random.one_in(15)) {
                check(realm_set_clear(set.get()), "realm_set_clear");
                std::printf(" clear");
                return;
            }
            for (size_t i = 0; i < n; ++i) {
                bool changed = false;
                auto v = value(p.type, nullable, s);
                if (removes)
                    check(realm_set_erase(set.get(), v, &changed), "realm_set_erase");
                else
                    check(realm_set_insert(set.get(), v, nullptr, &changed), "realm_set_insert");
                done += changed;
            }
            check(realm_set_size(set.get(), &size), "realm_set_size");
        }
        else {
            auto dictionary = own(realm_get_dictionary(holder_object.get(), holder_keys[c]));
            Style key_style{0, 1 + random.below(random.one_in(4) ? 80 : 9), s.different, false};
            for (size_t i = 0; i < n; ++i) {
                bool changed = false;
                auto k = value(RLM_PROPERTY_TYPE_STRING, false, key_style);
                if (removes)
                    check(realm_dictionary_erase(dictionary.get(), k, &changed), "realm_dictionary_erase");
                else
                    check(realm_dictionary_insert(dictionary.get(), k, value(p.type, nullable, s), nullptr, &changed),
                          "realm_dictionary_insert");
                done += changed;
            }
            check(realm_dictionary_size(dictionary.get(), &size), "realm_dictionary_size");
        }
        std::printf(" %s %zu of %zu, now %zu", removes ? "remove" : "change", done, n, size);
    }

    void write()
    {
        check(realm_begin_write(realm.get()), "realm_begin_write");
        std::printf("write");
        do {
            switch (random.below(8)) {
                case 0:
                case 1:
                    create_objects();
                    break;
                case 2:
                case 3:
                    change_column();
                    break;
                case 4:
                    delete_objects();
                    break;
                default:
                    change_collection();
            }
        } while (random.one_in(2));
        if (random.one_in(8)) {
            check(realm_rollback(realm.get()), "realm_rollback");
            std::printf(" rollback");
        }
        else {
            check(realm_commit(realm.get()), "realm_commit");
        }
        print_versions();
    }

    /// Many versions of small changes, which makes and uses free space in the file.
    void small_writes()
    {
        size_t n = 1 + random.below(12);
        for (size_t i = 0; i < n; ++i) {
            check(realm_begin_write(realm.get()), "realm_begin_write");
            change_column();
            check(realm_commit(realm.get()), "realm_commit");
        }
        print_versions();
    }

    void print_versions()
    {
        uint64_t versions = 0;
        struct stat info{};
        check(realm_get_num_versions(realm.get(), &versions), "realm_get_num_versions");
        check(stat(file.c_str(), &info) == 0, "stat");
        std::printf(" versions %" PRIu64 " size %lld", versions, static_cast<long long>(info.st_size));
    }

    // ---- Versions and files ----

    void keep_version()
    {
        std::printf("keep");
        auto old = own(realm_freeze(realm.get()));
        check(bool(old), "realm_freeze");
        auto now = hash(old.get());
        std::printf(" %016" PRIx64, now);
        olds.push_back({std::move(old), now});
    }

    void leave_version()
    {
        if (olds.empty())
            return;
        size_t i = random.below(olds.size());
        auto now = hash(olds[i].realm.get());
        std::printf("leave %016" PRIx64, now);
        check(now == olds[i].hash, "an old version changed");
        olds.erase(olds.begin() + i);
    }

    void reopen()
    {
        std::printf("reopen");
        olds.clear();
        check(realm_close(realm.get()), "realm_close");
        realm.reset();
        open();
        std::printf(" %016" PRIx64, hash(realm.get()));
        print_versions();
    }

    void compact()
    {
        std::printf("compact");
        bool did_compact = false;
        report(realm_compact(realm.get(), &did_compact));
        std::printf(" %d", did_compact);
        print_versions();
    }

    void copy()
    {
        std::printf("copy");
        auto to = path + ".copied";
        realm_delete_files(to.c_str(), nullptr);
        std::vector<uint8_t> other_key(random.one_in(2) ? 64 : 0, uint8_t(random.next()));
        if (!report_copy(to, other_key))
            return;
        auto config = make_config(to.c_str(), RLM_SCHEMA_MODE_IMMUTABLE);
        if (!other_key.empty())
            check(realm_config_set_encryption_key(config.get(), other_key.data(), 64), "realm_config_set_encryption_key");
        auto copied = own(realm_open(config.get()));
        check(bool(copied), "realm_open");
        auto one = hash(copied.get()), two = hash(realm.get());
        check(one == two, "the copy is different");
        std::printf(" %016" PRIx64, one);
        check(realm_close(copied.get()), "realm_close");
        realm_delete_files(to.c_str(), nullptr);
    }

    bool report_copy(const std::string& to, const std::vector<uint8_t>& key)
    {
        bool ok = realm_convert_with_path(realm.get(), to.c_str(), {key.data(), key.size()}, false);
        report(ok);
        return ok;
    }

    void query()
    {
        size_t c = 1 + random.below(columns.size() - 1);
        auto& column = columns[c];
        if (column.type == RLM_PROPERTY_TYPE_OBJECT)
            return;
        auto s = style();
        auto v = value(column.type, column.flags & RLM_PROPERTY_NULLABLE, s);
        size_t count = objects();
        if (count > 0 && !random.one_in(4))
            check(realm_get_value(object(random.below(count)).get(), keys[c], &v), "realm_get_value");
        static const char* const operators[] = {"==", "!=", "<", ">="};
        bool ordered = column.type != RLM_PROPERTY_TYPE_BOOL && column.type != RLM_PROPERTY_TYPE_MIXED && v.type != RLM_TYPE_NULL;
        std::string text = column.name + " " + operators[random.below(ordered ? 4 : 2)] + " $0";
        std::printf("query %s", text.c_str());
        realm_query_arg_t arg{1, false, &v};
        auto query = own(realm_query_parse(realm.get(), table, text.c_str(), 1, &arg));
        if (!query)
            return report(false);
        auto found = own(realm_query_find_all(query.get()));
        check(bool(found), "realm_query_find_all");
        size_t n = 0;
        check(realm_results_count(found.get(), &n), "realm_results_count");
        Hash hash;
        for (size_t i = 0; i < n; ++i)
            hash.number(uint64_t(realm_object_get_key(own(realm_results_get_object(found.get(), i)).get())));
        std::printf(" %zu %016" PRIx64, n, hash.value);
        realm_value_t result{};
        bool any = false;
        if (realm_results_sum(found.get(), keys[c], &result, &any)) {
            print_value(result);
            check(realm_results_max(found.get(), keys[c], &result, &any), "realm_results_max");
            print_value(result);
        }
        else {
            realm_clear_last_error();
        }
    }

    void step()
    {
        switch (random.below(20)) {
            case 0:
            case 1:
                if (olds.size() < 4)
                    keep_version();
                break;
            case 2:
                leave_version();
                break;
            case 3:
                reopen();
                break;
            case 4:
                compact();
                break;
            case 5:
                if (random.one_in(2))
                    copy();
                break;
            case 6:
            case 7:
            case 8:
                query();
                break;
            case 9:
            case 10:
                small_writes();
                break;
            default:
                write();
        }
        std::printf("\n");
    }

    /// A list with more than 1000 leaves of 1000, and a table with more than 256 leaves of 256 objects.
    void deep_trees()
    {
        realm_class_key_t small = 0;
        std::vector<realm_property_key_t> small_keys;
        find_keys(SMALL, small, small_keys);
        size_t c = 0;
        while (collections[c].name != "list_int")
            ++c;
        auto s = style();
        s.bits = std::min(s.bits, 4);
        bool spread = random.one_in(2);
        for (int part = 0; part < 3; ++part) {
            check(realm_begin_write(realm.get()), "realm_begin_write");
            auto object = own(realm_object_find_with_primary_key(realm.get(), holder, integer(0), nullptr));
            auto list = own(realm_get_list(object.get(), holder_keys[c]));
            size_t size = 0;
            check(realm_list_size(list.get(), &size), "realm_list_size");
            for (size_t i = 0; i < (spread ? 350000 : 520000); ++i, ++size)
                check(realm_list_insert(list.get(), spread ? random.below(size + 1) : size, integer(number(s))), "realm_list_insert");
            for (size_t i = 0; i < 25000; ++i) {
                auto created = own(realm_object_create(realm.get(), small));
                check(bool(created) && realm_set_value(created.get(), small_keys[0], integer(number(s)), false), "realm_set_value");
            }
            check(realm_commit(realm.get()), "realm_commit");
            std::printf("deep %zu", size);
            print_versions();
            std::printf(" %016" PRIx64 "\n", hash(realm.get()));
        }
        check(realm_begin_write(realm.get()), "realm_begin_write");
        auto all = own(realm_object_find_all(realm.get(), small));
        size_t count = 0;
        check(realm_results_count(all.get(), &count), "realm_results_count");
        auto snapshot = own(realm_results_snapshot(all.get()));
        size_t first = random.below(count / 2), n = random.one_in(3) ? count - first : 2000;
        for (size_t i = first; i < first + n; ++i)
            check(realm_object_delete(own(realm_results_get_object(snapshot.get(), i)).get()), "realm_object_delete");
        auto object = own(realm_object_find_with_primary_key(realm.get(), holder, integer(0), nullptr));
        auto list = own(realm_get_list(object.get(), holder_keys[c]));
        size_t size = 0;
        check(realm_list_size(list.get(), &size), "realm_list_size");
        for (size_t i = size * 9 / 10, at = random.below(size - i); i > 0; --i)
            check(realm_list_erase(list.get(), at), "realm_list_erase");
        check(realm_commit(realm.get()), "realm_commit");
        std::printf("deep, less");
        print_versions();
        std::printf(" %016" PRIx64 "\n", hash(realm.get()));
    }

    void run(size_t steps)
    {
        for (size_t i = 0; i < steps; ++i)
            step();
        std::printf("end %016" PRIx64 "\n", hash(realm.get()));
        while (!olds.empty())
            leave_version();
        std::printf("\n");
        if (!key.empty())
            check(realm_convert_with_path(realm.get(), path.c_str(), {nullptr, 0}, false), "realm_convert_with_path");
        check(realm_close(realm.get()), "realm_close");
        realm.reset();
        if (!key.empty())
            realm_delete_files(file.c_str(), nullptr);
    }
};

int run(uint64_t seed, size_t operations, const char* path)
{
    Driver driver(seed, path);
    // These take a few seconds.
    if (seed % 100 == 7)
        driver.deep_trees();
    driver.run(operations / 5);
    return 0;
}

} // namespace

int main(int argc, char** argv)
{
    return probe_main(argc, argv, run);
}
