// Drives lists, sets and dictionaries through the public C API only.
//
//   collections_probe run <seed> <operations> <new.realm>   random operations, prints the outcome of each
//   collections_probe dump <file.realm>                     prints the whole content of a file
//
// Built twice, against the oracle and against the hybrid. For one seed both must print the same and write
// the same file, and each must read the file of the other. Nothing here knows how an object is laid out in
// memory or when memory is allocated, so this stays valid when a class gets an ordinary Rust type.

#include <realm.h>

#include <algorithm>
#include <cinttypes>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <deque>
#include <memory>
#include <string>
#include <vector>

namespace {

// ---- Handles, errors ----

struct Release {
    void operator()(void* p) const
    {
        realm_release(p);
    }
};
template <class T>
using Ptr = std::unique_ptr<T, Release>;
template <class T>
Ptr<T> own(T* p)
{
    return Ptr<T>(p);
}

[[noreturn]] void fail(const char* what)
{
    realm_error_t err;
    std::fflush(stdout);
    if (realm_get_last_error(&err))
        std::fprintf(stderr, "collections_probe: %s: %s\n", what, err.message);
    else
        std::fprintf(stderr, "collections_probe: %s\n", what);
    std::exit(1);
}

void check(bool ok, const char* what)
{
    if (!ok)
        fail(what);
}

/// Prints the error of the call that just failed, or that there is none.
void print_error()
{
    realm_error_t err;
    if (realm_get_last_error(&err)) {
        std::printf(" error %d/%u \"%s\"", int(err.error), unsigned(err.categories), err.message);
        realm_clear_last_error();
    }
    else {
        std::printf(" failed without an error");
    }
}

// ---- Values ----

struct Kind {
    const char* name;
    realm_property_type_e type;
};
constexpr Kind KINDS[] = {
    {"int", RLM_PROPERTY_TYPE_INT},           {"bool", RLM_PROPERTY_TYPE_BOOL},
    {"string", RLM_PROPERTY_TYPE_STRING},     {"binary", RLM_PROPERTY_TYPE_BINARY},
    {"timestamp", RLM_PROPERTY_TYPE_TIMESTAMP}, {"float", RLM_PROPERTY_TYPE_FLOAT},
    {"double", RLM_PROPERTY_TYPE_DOUBLE},     {"decimal", RLM_PROPERTY_TYPE_DECIMAL128},
    {"oid", RLM_PROPERTY_TYPE_OBJECT_ID},     {"uuid", RLM_PROPERTY_TYPE_UUID},
    {"mixed", RLM_PROPERTY_TYPE_MIXED},       {"link", RLM_PROPERTY_TYPE_OBJECT},
};

void print_bytes(const void* data, size_t size)
{
    auto bytes = static_cast<const unsigned char*>(data);
    uint64_t hash = 14695981039346656037u;
    for (size_t i = 0; i < size; ++i) {
        hash = (hash ^ bytes[i]) * 1099511628211u;
        if (i < 24)
            std::printf(bytes[i] >= 32 && bytes[i] < 127 && bytes[i] != '\\' ? "%c" : "\\%02x", bytes[i]);
    }
    if (size > 24)
        std::printf("..%zu#%016" PRIx64, size, hash);
}

void print_value(const realm_value_t& v)
{
    switch (v.type) {
        case RLM_TYPE_NULL:
            std::printf("null");
            break;
        case RLM_TYPE_INT:
            std::printf("i%" PRId64, v.integer);
            break;
        case RLM_TYPE_BOOL:
            std::printf("b%d", v.boolean);
            break;
        case RLM_TYPE_STRING:
            std::printf("\"");
            print_bytes(v.string.data, v.string.size);
            std::printf("\"");
            break;
        case RLM_TYPE_BINARY:
            std::printf("<");
            print_bytes(v.binary.data, v.binary.size);
            std::printf(">");
            break;
        case RLM_TYPE_TIMESTAMP:
            std::printf("t%" PRId64 ".%d", v.timestamp.seconds, v.timestamp.nanoseconds);
            break;
        case RLM_TYPE_FLOAT:
            std::printf("f%a", double(v.fnum));
            break;
        case RLM_TYPE_DOUBLE:
            std::printf("d%a", v.dnum);
            break;
        case RLM_TYPE_DECIMAL128:
            std::printf("D%016" PRIx64 "%016" PRIx64, v.decimal128.w[1], v.decimal128.w[0]);
            break;
        case RLM_TYPE_OBJECT_ID:
            std::printf("o");
            for (auto b : v.object_id.bytes)
                std::printf("%02x", b);
            break;
        case RLM_TYPE_UUID:
            std::printf("u");
            for (auto b : v.uuid.bytes)
                std::printf("%02x", b);
            break;
        case RLM_TYPE_LINK:
            std::printf("L%u:%" PRId64, v.link.target_table, v.link.target);
            break;
        case RLM_TYPE_LIST:
            std::printf("list");
            break;
        case RLM_TYPE_DICTIONARY:
            std::printf("dictionary");
            break;
    }
}

struct Random {
    uint64_t state;
    uint64_t next()
    {
        // splitmix64
        uint64_t z = (state += 0x9e3779b97f4a7c15u);
        z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9u;
        z = (z ^ (z >> 27)) * 0x94d049bb133111ebu;
        return z ^ (z >> 31);
    }
    size_t below(size_t n)
    {
        return size_t(next() % n);
    }
    bool one_in(size_t n)
    {
        return below(n) == 0;
    }
};

/// Values from small sets, so that finding, inserting twice and erasing hit something. They are at the
/// limits of the widths of the file format.
struct Values {
    Random& random;
    std::vector<realm_value_t> links;
    std::deque<std::string> strings;

    explicit Values(Random& random)
        : random(random)
    {
        for (size_t size : {0, 1, 3, 7, 8, 14, 15, 16, 31, 32, 62, 63, 64, 65, 300, 5000}) {
            for (char first : {'a', 'B', '\0', '\xc3'}) {
                std::string s;
                for (size_t i = 0; i < size; ++i)
                    s += i == 0 ? first : i == 1 && first == '\xc3' ? '\xa9' : char('a' + (i * 7 + size) % 26);
                if (first == '\xc3' && size == 1)
                    s = "z";
                strings.push_back(s);
            }
        }
    }

    realm_value_t null()
    {
        realm_value_t v{};
        v.type = RLM_TYPE_NULL;
        return v;
    }

    realm_value_t of(int64_t i)
    {
        realm_value_t v{};
        v.type = RLM_TYPE_INT;
        v.integer = i;
        return v;
    }

    realm_value_t of(const std::string& s)
    {
        realm_value_t v{};
        v.type = RLM_TYPE_STRING;
        v.string = {s.data(), s.size()};
        return v;
    }

    int64_t integer()
    {
        static const int64_t ints[] = {0,     1,      2,       3,      4,          15,         16,        127,       -1,
                                       -128,  -129,   128,     255,    32767,      -32768,     32768,     65536,     2147483647,
                                       -2147483648LL, 2147483648LL,    INT64_MAX,  INT64_MIN,  1000000007, 42,       5};
        return ints[random.below(random.one_in(4) ? std::size(ints) : 7)];
    }

    realm_value_t get(realm_property_type_e type)
    {
        realm_value_t v{};
        switch (type) {
            case RLM_PROPERTY_TYPE_INT:
                return of(integer());
            case RLM_PROPERTY_TYPE_BOOL:
                v.type = RLM_TYPE_BOOL;
                v.boolean = random.one_in(2);
                return v;
            case RLM_PROPERTY_TYPE_STRING:
                // Mostly short ones.
                return of(strings[random.below(random.one_in(6) ? strings.size() : 24)]);
            case RLM_PROPERTY_TYPE_BINARY: {
                const auto& s = strings[random.below(random.one_in(6) ? strings.size() : 24)];
                v.type = RLM_TYPE_BINARY;
                v.binary = {reinterpret_cast<const uint8_t*>(s.data()), s.size()};
                return v;
            }
            case RLM_PROPERTY_TYPE_TIMESTAMP: {
                v.type = RLM_TYPE_TIMESTAMP;
                int64_t s = integer();
                int32_t ns = int32_t(random.below(3)) * 499999999;
                v.timestamp = {s, s < 0 ? -ns : ns};
                return v;
            }
            case RLM_PROPERTY_TYPE_FLOAT: {
                static const float f[] = {0.f, -0.f, 1.5f, -2.25f, 1e30f, -1e-30f, INFINITY, -INFINITY, 3.f, NAN};
                v.type = RLM_TYPE_FLOAT;
                v.fnum = f[random.below(std::size(f))];
                return v;
            }
            case RLM_PROPERTY_TYPE_DOUBLE: {
                static const double d[] = {0., -0., 1.5, -2.25, 1e300, -1e-300, INFINITY, -INFINITY, 3., NAN, 0.1};
                v.type = RLM_TYPE_DOUBLE;
                v.dnum = d[random.below(std::size(d))];
                return v;
            }
            case RLM_PROPERTY_TYPE_DECIMAL128: {
                // 0, 1, -1, 1.5, a large one, one with a small exponent, infinity
                static const realm_decimal128_t d[] = {
                    {{0, 0x3040000000000000}},          {{1, 0x3040000000000000}},  {{1, 0xb040000000000000}},
                    {{15, 0x303e000000000000}},         {{7, 0x5000000000000000}},  {{9, 0x1000000000000000}},
                    {{0xffffffffffff, 0x3040000000000000}}, {{0, 0x7800000000000000}}, {{10, 0x303e000000000000}}};
                v.type = RLM_TYPE_DECIMAL128;
                v.decimal128 = d[random.below(std::size(d))];
                return v;
            }
            case RLM_PROPERTY_TYPE_OBJECT_ID:
                v.type = RLM_TYPE_OBJECT_ID;
                v.object_id.bytes[random.below(12)] = uint8_t(random.below(2) * 255);
                v.object_id.bytes[11] = uint8_t(random.below(4));
                return v;
            case RLM_PROPERTY_TYPE_UUID:
                v.type = RLM_TYPE_UUID;
                v.uuid.bytes[random.below(16)] = uint8_t(random.below(2) * 255);
                v.uuid.bytes[15] = uint8_t(random.below(4));
                return v;
            case RLM_PROPERTY_TYPE_OBJECT:
                return links[random.below(links.size())];
            default: {
                size_t kind = random.below(std::size(KINDS) + 1);
                return kind == std::size(KINDS) || KINDS[kind].type == RLM_PROPERTY_TYPE_MIXED
                           ? null()
                           : get(KINDS[kind].type);
            }
        }
    }

    /// Mostly a value that fits, sometimes null, and rarely one of any type.
    realm_value_t any_for(realm_property_type_e type)
    {
        if (random.one_in(40))
            return get(RLM_PROPERTY_TYPE_MIXED);
        return random.one_in(8) ? null() : get(type);
    }

    realm_value_t key()
    {
        static const std::string keys[] = {"a", "b", "c", "key", "Key", "", "a longer key that is not in place", "k1",
                                           "k2", "k3", "k4", "k5", "\xc3\xa9", "a.b", "$c", "x y"};
        return random.one_in(60) ? of(integer()) : of(keys[random.below(std::size(keys))]);
    }
};

// ---- Realms ----

Ptr<realm_scheduler_t> make_scheduler()
{
    return own(realm_scheduler_new(
        nullptr, nullptr, [](realm_userdata_t, realm_work_queue_t*) {}, [](realm_userdata_t) { return true; },
        [](const realm_userdata_t, const realm_userdata_t) { return true; }, [](realm_userdata_t) { return false; }));
}

Ptr<realm_config_t> make_config(const char* path, realm_schema_mode_e mode)
{
    auto config = own(realm_config_new());
    realm_config_set_path(config.get(), path);
    realm_config_set_schema_mode(config.get(), mode);
    realm_config_set_automatic_change_notifications(config.get(), false);
    realm_config_set_cached(config.get(), false);
    auto scheduler = make_scheduler();
    realm_config_set_scheduler(config.get(), scheduler.get());
    return config;
}

struct Property {
    std::string name;
    realm_property_type_e type;
    realm_collection_type_e collection;
    int flags;
    const char* target;
};

/// A list, set and dictionary of each type, nullable and not where both exist.
std::vector<Property> make_properties()
{
    std::vector<Property> props{{"_id", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_PRIMARY_KEY, ""},
                                {"mixed", RLM_PROPERTY_TYPE_MIXED, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, ""}};
    constexpr std::pair<const char*, realm_collection_type_e> collections[] = {
        {"list_", RLM_COLLECTION_TYPE_LIST}, {"set_", RLM_COLLECTION_TYPE_SET}, {"dict_", RLM_COLLECTION_TYPE_DICTIONARY}};
    for (auto [prefix, collection] : collections) {
        for (auto& kind : KINDS) {
            bool is_link = kind.type == RLM_PROPERTY_TYPE_OBJECT;
            for (int nullable : {0, 1}) {
                bool must_be = kind.type == RLM_PROPERTY_TYPE_MIXED || (is_link && collection == RLM_COLLECTION_TYPE_DICTIONARY);
                if ((must_be && !nullable) || (is_link && !must_be && nullable))
                    continue;
                props.push_back({std::string(prefix) + kind.name + (nullable && !must_be ? "_null" : ""), kind.type,
                                 collection, nullable, is_link ? "C" : ""});
            }
        }
    }
    props.push_back({"list_embedded", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_LIST, 0, "E"});
    props.push_back({"dict_embedded", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_DICTIONARY, RLM_PROPERTY_NULLABLE, "E"});
    return props;
}

Ptr<realm_schema_t> make_schema(const std::vector<Property>& props)
{
    std::vector<realm_property_info_t> infos;
    for (auto& p : props)
        infos.push_back({p.name.c_str(), "", p.type, p.collection, p.target, "", 0, p.flags});
    realm_property_info_t embedded{"n", "", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, "", "", 0, 0};
    const realm_class_info_t classes[] = {{"C", "_id", infos.size(), 0, 0, RLM_CLASS_NORMAL},
                                          {"E", "", 1, 0, 0, RLM_CLASS_EMBEDDED}};
    const realm_property_info_t* lists[] = {infos.data(), &embedded};
    auto schema = own(realm_schema_new(classes, 2, lists));
    check(bool(schema), "realm_schema_new");
    return schema;
}

// ---- Content ----

void print_list(realm_list_t* list, int depth);
void print_dictionary(realm_dictionary_t* dict, int depth);

void indent(int depth)
{
    std::printf("\n%*s", depth * 2, "");
}

void print_list(realm_list_t* list, int depth)
{
    size_t size = 0;
    if (!realm_list_size(list, &size))
        return print_error();
    std::printf(" [%zu]", size);
    for (size_t i = 0; i < size; ++i) {
        realm_value_t v{};
        if (!realm_list_get(list, i, &v)) {
            print_error();
            continue;
        }
        if (v.type == RLM_TYPE_LIST || v.type == RLM_TYPE_DICTIONARY) {
            indent(depth);
            std::printf("[%zu]", i);
            if (v.type == RLM_TYPE_LIST)
                print_list(own(realm_list_get_list(list, i)).get(), depth + 1);
            else
                print_dictionary(own(realm_list_get_dictionary(list, i)).get(), depth + 1);
            continue;
        }
        std::printf(" ");
        print_value(v);
    }
}

void print_dictionary(realm_dictionary_t* dict, int depth)
{
    size_t size = 0;
    if (!realm_dictionary_size(dict, &size))
        return print_error();
    std::printf(" {%zu}", size);
    for (size_t i = 0; i < size; ++i) {
        realm_value_t k{}, v{};
        if (!realm_dictionary_get(dict, i, &k, &v)) {
            print_error();
            continue;
        }
        // The key is only valid until the next call.
        std::string key(k.string.data, k.string.size);
        k.string.data = key.data();
        if (v.type == RLM_TYPE_LIST || v.type == RLM_TYPE_DICTIONARY) {
            indent(depth);
            print_value(k);
            std::printf(":");
            if (v.type == RLM_TYPE_LIST)
                print_list(own(realm_dictionary_get_list(dict, k)).get(), depth + 1);
            else
                print_dictionary(own(realm_dictionary_get_dictionary(dict, k)).get(), depth + 1);
            continue;
        }
        std::printf(" ");
        print_value(k);
        std::printf(":");
        print_value(v);
    }
}

void print_set(realm_set_t* set)
{
    size_t size = 0;
    if (!realm_set_size(set, &size))
        return print_error();
    std::printf(" (%zu)", size);
    for (size_t i = 0; i < size; ++i) {
        realm_value_t v{};
        std::printf(" ");
        if (realm_set_get(set, i, &v))
            print_value(v);
        else
            print_error();
    }
}

void print_property(realm_object_t* obj, const realm_property_info_t& prop)
{
    switch (prop.collection_type) {
        case RLM_COLLECTION_TYPE_LIST:
            return print_list(own(realm_get_list(obj, prop.key)).get(), 2);
        case RLM_COLLECTION_TYPE_SET:
            return print_set(own(realm_get_set(obj, prop.key)).get());
        case RLM_COLLECTION_TYPE_DICTIONARY:
            return print_dictionary(own(realm_get_dictionary(obj, prop.key)).get(), 2);
        default:
            break;
    }
    realm_value_t v{};
    std::printf(" ");
    if (!realm_get_value(obj, prop.key, &v))
        print_error();
    else if (v.type == RLM_TYPE_LIST)
        print_list(own(realm_get_list(obj, prop.key)).get(), 2);
    else if (v.type == RLM_TYPE_DICTIONARY)
        print_dictionary(own(realm_get_dictionary(obj, prop.key)).get(), 2);
    else
        print_value(v);
}

/// Prints the schema, all objects and the values of all their properties.
void dump(realm_t* realm)
{
    std::vector<realm_class_key_t> classes(realm_get_num_classes(realm));
    size_t n = 0;
    check(realm_get_class_keys(realm, classes.data(), classes.size(), &n), "realm_get_class_keys");
    std::vector<realm_class_info_t> infos(n);
    for (size_t i = 0; i < n; ++i)
        check(realm_get_class(realm, classes[i], &infos[i]), "realm_get_class");
    std::sort(infos.begin(), infos.end(), [](auto& a, auto& b) { return std::strcmp(a.name, b.name) < 0; });
    std::printf("schema version %" PRIu64 "\n", realm_get_schema_version(realm));
    for (auto& cls : infos) {
        std::vector<realm_property_info_t> props(cls.num_properties + cls.num_computed_properties);
        check(realm_get_class_properties(realm, cls.key, props.data(), props.size(), &n), "realm_get_class_properties");
        props.resize(n);
        size_t count = 0;
        check(realm_get_num_objects(realm, cls.key, &count), "realm_get_num_objects");
        std::printf("class %s key %u primary key \"%s\" flags %d objects %zu\n", cls.name, cls.key, cls.primary_key,
                    cls.flags, count);
        for (auto& p : props)
            std::printf("  %s key %" PRId64 " type %d collection %d flags %d target \"%s\"\n", p.name, p.key, int(p.type),
                        int(p.collection_type), p.flags, p.link_target);
        auto all = own(realm_object_find_all(realm, cls.key));
        check(bool(all), "realm_object_find_all");
        for (size_t i = 0; i < count; ++i) {
            auto obj = own(realm_results_get_object(all.get(), i));
            check(bool(obj), "realm_results_get_object");
            std::printf(" object %" PRId64 "\n", realm_object_get_key(obj.get()));
            for (auto& p : props) {
                if (p.type == RLM_PROPERTY_TYPE_LINKING_OBJECTS)
                    continue;
                std::printf("  %s:", p.name);
                print_property(obj.get(), p);
                std::printf("\n");
            }
        }
    }
}

int dump_file(const char* path)
{
    // Immutable: opening changes nothing in the file and makes no other files.
    auto realm = own(realm_open(make_config(path, RLM_SCHEMA_MODE_IMMUTABLE).get()));
    check(bool(realm), "realm_open");
    dump(realm.get());
    check(realm_close(realm.get()), "realm_close");
    return 0;
}

// ---- Random operations ----

struct Driver {
    Random random;
    Values values{random};
    Ptr<realm_t> realm;
    std::vector<realm_property_info_t> props;
    realm_class_key_t cls = 0;
    std::vector<int64_t> ids;
    int64_t next_id = 0;
    /// The object that has the collection in use. `remove_all` of a collection that links to it erases the collection
    /// too, while it is in use. The C++ code goes on with the freed memory after that, so it is left out.
    realm_object_key_t owner = 0;
    /// If objects are deleted in this run. Then the property of any type gets no link and no collection. The C++ code
    /// deletes such an object wrongly: it removes a link while it has an accessor of the array that this changes, and it
    /// erases or inserts after the end of the array with the keys of the collections, which can be too short.
    bool deletes = random.one_in(2);
    /// If the collection in use has links to objects of class `C`.
    bool has_objects = false;

    explicit Driver(uint64_t seed)
        : random{seed}
    {
    }

    void create_object()
    {
        auto obj = own(realm_object_create_with_primary_key(realm.get(), cls, values.of(next_id)));
        check(bool(obj), "realm_object_create_with_primary_key");
        ids.push_back(next_id++);
        values.links.push_back(link_to(realm_object_get_key(obj.get())));
    }

    realm_value_t link_to(realm_object_key_t key) const
    {
        realm_value_t link{};
        link.type = RLM_TYPE_LINK;
        link.link = {cls, key};
        return link;
    }

    /// Forgets the objects that do not exist anymore, because `remove_all` deletes what the links point to.
    void keep_objects()
    {
        for (size_t i = 0; i < ids.size();) {
            bool found = false;
            auto obj = own(realm_object_find_with_primary_key(realm.get(), cls, values.of(ids[i]), &found));
            if (found) {
                ++i;
                continue;
            }
            ids.erase(ids.begin() + i);
            values.links.erase(values.links.begin() + i);
        }
        while (ids.size() < 6)
            create_object();
    }

    Ptr<realm_object_t> object(size_t ndx)
    {
        auto obj = own(realm_object_find_with_primary_key(realm.get(), cls, values.of(ids[ndx]), nullptr));
        check(bool(obj), "realm_object_find_with_primary_key");
        owner = realm_object_get_key(obj.get());
        return obj;
    }

    /// An index that is mostly in range.
    size_t index(size_t size)
    {
        return random.one_in(30) ? size + random.below(3) : random.below(size + 1);
    }

    void report(bool ok)
    {
        if (ok)
            std::printf(" ok");
        else
            print_error();
    }

    template <class T>
    bool report(const Ptr<T>& p)
    {
        report(bool(p));
        return bool(p);
    }

    /// `keys`: the results are the keys of a dictionary. The C++ code aborts for an aggregate of those, and uses freed
    /// memory after a filter.
    void results(Ptr<realm_results_t> r, bool keys = false)
    {
        if (!report(r))
            return;
        static const char* const sorts[] = {"_id DESCENDING", "mixed ASCENDING, _id ASC", "mixed DESC", "self ASC", "@self ASC"};
        static const char* const distincts[] = {"mixed", "_id", "mixed, _id", "self"};
        for (int step = 0; step < 3 && random.one_in(2); ++step) {
            Ptr<realm_results_t> next;
            // The C API can sort and filter only objects. For other values it is an error.
            switch (!keys && (has_objects || random.one_in(10)) ? random.below(5) : 2 + random.below(2)) {
                case 0: {
                    auto sort = sorts[random.below(std::size(sorts))];
                    std::printf(" sort %s", sort);
                    next.reset(realm_results_sort(r.get(), sort));
                    break;
                }
                case 1: {
                    auto distinct = distincts[random.below(std::size(distincts))];
                    std::printf(" distinct %s", distinct);
                    next.reset(realm_results_distinct(r.get(), distinct));
                    break;
                }
                case 2: {
                    size_t n = 1 + random.below(4); // The C++ code crashes for a distinct of no links at all.
                    std::printf(" limit %zu", n);
                    next.reset(realm_results_limit(r.get(), n));
                    break;
                }
                case 3:
                    std::printf(" snapshot");
                    next.reset(realm_results_snapshot(r.get()));
                    break;
                default: {
                    realm_value_t v = values.get(RLM_PROPERTY_TYPE_MIXED);
                    realm_query_arg_t arg{1, false, &v};
                    static const char* const queries[] = {"mixed == $0", "mixed != $0", "_id > $0", "_id <= $0", "self != $0"};
                    auto text = queries[random.below(std::size(queries))];
                    std::printf(" filter %s ", text);
                    print_value(v);
                    auto query = own(realm_query_parse_for_results(r.get(), text, 1, &arg));
                    if (query)
                        next.reset(realm_results_filter(r.get(), query.get()));
                    break;
                }
            }
            if (!report(next))
                return;
            r = std::move(next);
        }
        size_t count = 0;
        if (!realm_results_count(r.get(), &count))
            return print_error();
        std::printf(" count %zu", count);
        for (size_t i = 0; i < count; ++i) {
            realm_value_t v{};
            std::printf(" ");
            if (realm_results_get(r.get(), i, &v))
                print_value(v);
            else
                print_error();
        }
        if (count > 0) {
            realm_value_t v{};
            size_t at = 0;
            bool found = false;
            realm_results_get(r.get(), random.below(count), &v);
            std::printf(" find ");
            print_value(v);
            if (realm_results_find(r.get(), &v, &at, &found))
                std::printf(" %d %zd", found, ssize_t(at));
            else
                print_error();
        }
        if (keys)
            return;
        using Aggregate = bool (*)(realm_results_t*, realm_property_key_t, realm_value_t*, bool*);
        static const std::pair<const char*, Aggregate> aggregates[] = {
            {"min", realm_results_min}, {"max", realm_results_max}, {"sum", realm_results_sum}, {"avg", realm_results_average}};
        for (auto [name, f] : aggregates) {
            realm_value_t v{};
            bool found = false;
            std::printf(" %s", name);
            if (!f(r.get(), RLM_INVALID_PROPERTY_KEY, &v, &found)) {
                print_error();
                continue;
            }
            std::printf(" %d ", found);
            print_value(v);
        }
    }

    void nested(Ptr<realm_list_t> list, int depth)
    {
        if (report(list) && depth < 4)
            list_op(list.get(), RLM_PROPERTY_TYPE_MIXED, false, depth + 1);
    }

    void nested(Ptr<realm_dictionary_t> dict, int depth)
    {
        if (report(dict) && depth < 4)
            dictionary_op(dict.get(), RLM_PROPERTY_TYPE_MIXED, false, depth + 1);
    }

    /// Asking for a collection where there is another value is undefined upstream.
    static realm_value_type_e type_at(realm_list_t* list, size_t ndx)
    {
        realm_value_t v{};
        realm_list_get(list, ndx, &v);
        realm_clear_last_error();
        return v.type;
    }

    static realm_value_type_e type_at(realm_dictionary_t* dict, realm_value_t key)
    {
        realm_value_t v{};
        bool found = false;
        realm_dictionary_find(dict, key, &v, &found);
        realm_clear_last_error();
        return v.type;
    }

    static realm_value_type_e type_at(realm_object_t* obj, realm_property_key_t key)
    {
        realm_value_t v{};
        realm_get_value(obj, key, &v);
        realm_clear_last_error();
        return v.type;
    }

    realm_value_t value_for(realm_property_type_e type, int depth)
    {
        auto v = values.any_for(type);
        // The C++ code fails to erase and to reset links that are in a collection in a collection.
        return depth > 0 && v.type == RLM_TYPE_LINK ? values.null() : v;
    }

    void embedded(Ptr<realm_object_t> obj)
    {
        if (!report(obj))
            return;
        realm_property_key_t key = 0;
        size_t n = 0;
        check(realm_get_property_keys(realm.get(), realm_object_get_table(obj.get()), &key, 1, &n), "realm_get_property_keys");
        report(realm_set_value(obj.get(), key, values.of(values.integer()), false));
    }

    void list_op(realm_list_t* list, realm_property_type_e type, bool is_embedded, int depth = 0)
    {
        size_t size = 0;
        if (!realm_list_size(list, &size))
            return print_error();
        size_t ndx = index(size);
        bool deletes_itself = false;
        // Many more that add than that clear, so that lists grow to more than one leaf.
        switch (size_t op = random.below(100); type == RLM_PROPERTY_TYPE_MIXED && op < 12 ? 100 + op % 6 : op) {
            case 0 ... 54: {
                if (is_embedded) {
                    std::printf("insert_embedded %zu", ndx);
                    return embedded(own(realm_list_insert_embedded(list, ndx)));
                }
                auto v = value_for(type, depth);
                std::printf("insert %zu ", ndx);
                print_value(v);
                // Sometimes many at once.
                size_t times = random.one_in(40) ? 300 : 1;
                bool ok = true;
                for (size_t i = 0; ok && i < times; ++i)
                    ok = realm_list_insert(list, ndx, v);
                return report(ok);
            }
            case 55 ... 64: {
                if (is_embedded) {
                    std::printf("set_embedded %zu", ndx);
                    return embedded(own(realm_list_set_embedded(list, ndx)));
                }
                auto v = value_for(type, depth);
                std::printf("set %zu ", ndx);
                print_value(v);
                return report(realm_list_set(list, ndx, v));
            }
            case 65 ... 76:
                std::printf("erase %zu", ndx);
                return report(realm_list_erase(list, ndx));
            case 77 ... 82: {
                size_t to = index(size);
                std::printf("move %zu %zu", ndx, to);
                // The C++ code frees a collection that is moved, but still uses it.
                if (auto at = type_at(list, ndx); at == RLM_TYPE_LIST || at == RLM_TYPE_DICTIONARY)
                    return;
                return report(realm_list_move(list, ndx, to));
            }
            case 83 ... 88: {
                auto v = value_for(type, depth);
                size_t at = 0;
                bool found = false;
                std::printf("find ");
                print_value(v);
                bool ok = realm_list_find(list, &v, &at, &found);
                report(ok);
                if (ok)
                    std::printf(" %d %zd", found, ssize_t(at));
                return;
            }
            case 89 ... 95:
                std::printf("results");
                return results(own(realm_list_to_results(list)));
            case 96 ... 97: {
                std::printf("linked %zu", ndx);
                auto obj = own(realm_list_get_linked_object(list, ndx));
                if (report(obj))
                    std::printf(" %" PRId64, realm_object_get_key(obj.get()));
                return;
            }
            case 98:
                if (!deletes || random.one_in(2)) {
                    std::printf("clear");
                    return report(realm_list_clear(list));
                }
                std::printf("remove_all");
                if (auto self = link_to(owner); !realm_list_find(list, &self, &ndx, &deletes_itself) || !deletes_itself) {
                    realm_clear_last_error();
                    return report(realm_list_remove_all(list));
                }
                return;
            case 100:
                std::printf("insert_list %zu", ndx);
                return nested(own(realm_list_insert_list(list, ndx)), depth);
            case 101:
                std::printf("insert_dictionary %zu", ndx);
                return nested(own(realm_list_insert_dictionary(list, ndx)), depth);
            case 102:
                std::printf("set_list %zu", ndx);
                return nested(own(realm_list_set_list(list, ndx)), depth);
            case 103:
                std::printf("set_dictionary %zu", ndx);
                return nested(own(realm_list_set_dictionary(list, ndx)), depth);
            case 104:
            case 105:
                std::printf("collection at %zu", ndx);
                if (type_at(list, ndx) == RLM_TYPE_LIST)
                    nested(own(realm_list_get_list(list, ndx)), depth);
                else if (type_at(list, ndx) == RLM_TYPE_DICTIONARY)
                    nested(own(realm_list_get_dictionary(list, ndx)), depth);
                return;
            default: {
                realm_value_t v{};
                std::printf("get %zu ", ndx);
                if (realm_list_get(list, ndx, &v))
                    print_value(v);
                else
                    print_error();
            }
        }
    }

    void set_op(realm_set_t* set, realm_property_type_e type)
    {
        size_t size = 0;
        if (!realm_set_size(set, &size))
            return print_error();
        auto v = values.any_for(type);
        size_t at = 0;
        bool flag = false;
        switch (random.below(100)) {
            case 0 ... 59: {
                std::printf("insert ");
                print_value(v);
                bool ok = realm_set_insert(set, v, &at, &flag);
                report(ok);
                if (ok)
                    std::printf(" %d %zd", flag, ssize_t(at));
                return;
            }
            case 60 ... 74: {
                std::printf("erase ");
                print_value(v);
                bool ok = realm_set_erase(set, v, &flag);
                report(ok);
                if (ok)
                    std::printf(" %d", flag);
                return;
            }
            case 75 ... 84: {
                std::printf("find ");
                print_value(v);
                bool ok = realm_set_find(set, v, &at, &flag);
                report(ok);
                if (ok)
                    std::printf(" %d %zd", flag, ssize_t(at));
                return;
            }
            case 85 ... 93:
                std::printf("results");
                return results(own(realm_set_to_results(set)));
            case 94:
                std::printf("clear");
                return report(realm_set_clear(set));
            case 95:
                if (!deletes)
                    return;
                std::printf("remove_all");
                if (!realm_set_find(set, link_to(owner), &at, &flag) || !flag) {
                    realm_clear_last_error();
                    return report(realm_set_remove_all(set));
                }
                return;
            default: {
                size_t ndx = index(size);
                std::printf("get %zu ", ndx);
                if (realm_set_get(set, ndx, &v))
                    print_value(v);
                else
                    print_error();
            }
        }
    }

    void dictionary_op(realm_dictionary_t* dict, realm_property_type_e type, bool is_embedded, int depth = 0)
    {
        size_t size = 0;
        if (!realm_dictionary_size(dict, &size))
            return print_error();
        auto k = values.key();
        size_t at = 0;
        bool flag = false;
        auto with_key = [&](const char* what) {
            std::printf("%s ", what);
            print_value(k);
        };
        switch (size_t op = random.below(100); type == RLM_PROPERTY_TYPE_MIXED && op < 12 ? 100 + op % 4 : op) {
            case 0 ... 49: {
                if (is_embedded) {
                    with_key("insert_embedded");
                    return embedded(own(realm_dictionary_insert_embedded(dict, k)));
                }
                auto v = value_for(type, depth);
                with_key("insert");
                std::printf(" ");
                print_value(v);
                bool ok = realm_dictionary_insert(dict, k, v, &at, &flag);
                report(ok);
                if (ok)
                    std::printf(" %d %zd", flag, ssize_t(at));
                return;
            }
            case 50 ... 64: {
                with_key("erase");
                bool ok = realm_dictionary_erase(dict, k, &flag);
                report(ok);
                if (ok)
                    std::printf(" %d", flag);
                return;
            }
            case 65 ... 74: {
                realm_value_t v{};
                with_key("find");
                bool ok = realm_dictionary_find(dict, k, &v, &flag);
                report(ok);
                if (ok) {
                    std::printf(" %d ", flag);
                    print_value(v);
                }
                bool contains = false;
                report(realm_dictionary_contains_key(dict, k, &contains));
                std::printf(" %d", contains);
                return;
            }
            case 75 ... 80: {
                auto v = value_for(type, depth);
                std::printf("contains_value ");
                print_value(v);
                bool ok = realm_dictionary_contains_value(dict, v, &at);
                report(ok);
                if (ok)
                    std::printf(" %zd", ssize_t(at));
                return;
            }
            case 81 ... 87:
                std::printf("results");
                return results(own(realm_dictionary_to_results(dict)));
            case 88 ... 91: {
                realm_results_t* keys = nullptr;
                std::printf("keys");
                bool ok = realm_dictionary_get_keys(dict, &size, &keys);
                if (!ok)
                    return print_error();
                return results(own(keys), true);
            }
            case 92 ... 93: {
                with_key("linked");
                auto obj = own(realm_dictionary_get_linked_object(dict, k));
                if (report(obj))
                    std::printf(" %" PRId64, realm_object_get_key(obj.get()));
                return;
            }
            case 94:
                std::printf("clear");
                return report(realm_dictionary_clear(dict));
            case 100:
                with_key("insert_list");
                return nested(own(realm_dictionary_insert_list(dict, k)), depth);
            case 101:
                with_key("insert_dictionary");
                return nested(own(realm_dictionary_insert_dictionary(dict, k)), depth);
            case 102:
            case 103:
                with_key("collection at");
                if (type_at(dict, k) == RLM_TYPE_LIST)
                    nested(own(realm_dictionary_get_list(dict, k)), depth);
                else if (type_at(dict, k) == RLM_TYPE_DICTIONARY)
                    nested(own(realm_dictionary_get_dictionary(dict, k)), depth);
                return;
            default: {
                size_t ndx = index(size);
                realm_value_t v{};
                std::printf("get %zu ", ndx);
                if (!realm_dictionary_get(dict, ndx, &k, &v))
                    return print_error();
                print_value(k);
                std::printf(" ");
                print_value(v);
            }
        }
    }

    void value_op(realm_object_t* obj, realm_property_key_t key)
    {
        switch (deletes ? 0 : random.below(6)) {
            case 0: {
                auto v = values.get(RLM_PROPERTY_TYPE_MIXED);
                if (deletes && v.type == RLM_TYPE_LINK)
                    v = values.null();
                std::printf("set ");
                print_value(v);
                return report(realm_set_value(obj, key, v, false));
            }
            case 1:
                std::printf("set_list");
                return nested(own(realm_set_list(obj, key)), 0);
            case 2:
                std::printf("set_dictionary");
                return nested(own(realm_set_dictionary(obj, key)), 0);
            default:
                std::printf("collection");
                if (type_at(obj, key) == RLM_TYPE_LIST)
                    nested(own(realm_get_list(obj, key)), 0);
                else if (type_at(obj, key) == RLM_TYPE_DICTIONARY)
                    nested(own(realm_get_dictionary(obj, key)), 0);
                return;
        }
    }

    bool is_embedded(const realm_property_info_t& p)
    {
        return std::strcmp(p.link_target, "E") == 0;
    }

    /// One accessor is used for a few operations.
    void collection_ops(realm_object_t* obj, const realm_property_info_t& p)
    {
        has_objects = p.type == RLM_PROPERTY_TYPE_OBJECT && !is_embedded(p);
        Ptr<realm_list_t> list;
        Ptr<realm_set_t> set;
        Ptr<realm_dictionary_t> dict;
        switch (p.collection_type) {
            case RLM_COLLECTION_TYPE_LIST:
                list.reset(realm_get_list(obj, p.key));
                break;
            case RLM_COLLECTION_TYPE_SET:
                set.reset(realm_get_set(obj, p.key));
                break;
            case RLM_COLLECTION_TYPE_DICTIONARY:
                dict.reset(realm_get_dictionary(obj, p.key));
                break;
            default:
                break;
        }
        for (size_t i = 1 + random.below(12); i > 0; --i) {
            std::printf("  ");
            if (list)
                list_op(list.get(), p.type, is_embedded(p));
            else if (set)
                set_op(set.get(), p.type);
            else if (dict)
                dictionary_op(dict.get(), p.type, is_embedded(p));
            else if (p.collection_type == RLM_COLLECTION_TYPE_NONE)
                value_op(obj, p.key);
            else
                print_error();
            std::printf("\n");
        }
    }

    const realm_property_info_t& any_property()
    {
        return props[1 + random.below(props.size() - 1)];
    }

    /// Accessors that outlive the object, the transaction or the state that they were made in.
    void stale_accessors()
    {
        size_t ndx = random.below(ids.size());
        auto& p = any_property();
        has_objects = p.type == RLM_PROPERTY_TYPE_OBJECT && !is_embedded(p);
        auto obj = object(ndx);
        Ptr<realm_list_t> list;
        Ptr<realm_set_t> set;
        Ptr<realm_dictionary_t> dict;
        if (p.collection_type == RLM_COLLECTION_TYPE_LIST)
            list.reset(realm_get_list(obj.get(), p.key));
        if (p.collection_type == RLM_COLLECTION_TYPE_SET)
            set.reset(realm_get_set(obj.get(), p.key));
        if (p.collection_type == RLM_COLLECTION_TYPE_DICTIONARY)
            dict.reset(realm_get_dictionary(obj.get(), p.key));
        auto use = [&](const char* when) {
            std::printf("  %s:", when);
            if (list)
                std::printf(" valid %d", realm_list_is_valid(list.get())), print_list(list.get(), 2);
            if (set)
                std::printf(" valid %d", realm_set_is_valid(set.get())), print_set(set.get());
            if (dict)
                std::printf(" valid %d", realm_dictionary_is_valid(dict.get())), print_dictionary(dict.get(), 2);
            std::printf("\n");
        };
        std::printf("stale %s of %" PRId64 "\n", p.name, ids[ndx]);
        use("first");

        // A frozen copy does not change with the live one.
        check(realm_commit(realm.get()), "realm_commit");
        auto frozen = own(realm_freeze(realm.get()));
        check(bool(frozen), "realm_freeze");
        realm_list_t* frozen_list = nullptr;
        realm_set_t* frozen_set = nullptr;
        realm_dictionary_t* frozen_dict = nullptr;
        if (list)
            check(realm_list_resolve_in(list.get(), frozen.get(), &frozen_list), "realm_list_resolve_in");
        if (set)
            check(realm_set_resolve_in(set.get(), frozen.get(), &frozen_set), "realm_set_resolve_in");
        if (dict)
            check(realm_dictionary_resolve_in(dict.get(), frozen.get(), &frozen_dict), "realm_dictionary_resolve_in");
        auto owned_list = own(frozen_list);
        auto owned_set = own(frozen_set);
        auto owned_dict = own(frozen_dict);
        std::printf("  outside of a transaction: ");
        if (list)
            list_op(list.get(), p.type, is_embedded(p));
        if (set)
            set_op(set.get(), p.type);
        if (dict) {
            // Not an insert: the C++ code frees the old value before it finds that there is no transaction.
            auto k = values.key();
            bool found = false;
            std::printf("erase ");
            print_value(k);
            report(realm_dictionary_erase(dict.get(), k, &found));
        }
        std::printf("\n");
        check(realm_begin_write(realm.get()), "realm_begin_write");
        collection_ops(obj.get(), p);
        use("changed by another accessor");
        std::printf("  frozen:");
        if (frozen_list)
            print_list(frozen_list, 2);
        if (frozen_set)
            print_set(frozen_set);
        if (frozen_dict)
            print_dictionary(frozen_dict, 2);
        std::printf("\n");

        if (random.one_in(2)) {
            check(realm_rollback(realm.get()), "realm_rollback");
            use("rolled back");
            check(realm_begin_write(realm.get()), "realm_begin_write");
        }
        if (deletes && ids.size() > 4 && random.one_in(2)) {
            std::printf("  delete");
            bool ok = realm_object_delete(obj.get());
            report(ok);
            std::printf("\n");
            if (!ok) {
                // Upstream fails for some nested collections, and leaves the object half erased.
                check(realm_rollback(realm.get()), "realm_rollback");
                check(realm_begin_write(realm.get()), "realm_begin_write");
            }
            use("object deleted");
        }
    }

    void run(size_t operations)
    {
        check(realm_begin_write(realm.get()), "realm_begin_write");
        for (size_t i = 0; i < operations; ++i) {
            keep_objects();
            if (random.one_in(12)) {
                stale_accessors();
                continue;
            }
            size_t ndx = random.below(ids.size());
            auto& p = any_property();
            std::printf("%s of %" PRId64 "\n", p.name, ids[ndx]);
            collection_ops(object(ndx).get(), p);
            if (random.one_in(20)) {
                std::printf("commit\n");
                check(realm_commit(realm.get()), "realm_commit");
                check(realm_begin_write(realm.get()), "realm_begin_write");
            }
        }
        check(realm_commit(realm.get()), "realm_commit");
    }
};

int run(uint64_t seed, size_t operations, const char* path)
{
    realm_delete_files(path, nullptr);
    auto props = make_properties();
    auto schema = make_schema(props);
    auto config = make_config(path, RLM_SCHEMA_MODE_AUTOMATIC);
    realm_config_set_schema(config.get(), schema.get());
    realm_config_set_schema_version(config.get(), 1);

    Driver driver(seed);
    driver.realm.reset(realm_open(config.get()));
    check(bool(driver.realm), "realm_open");
    bool found = false;
    realm_class_info_t info{};
    check(realm_find_class(driver.realm.get(), "C", &found, &info) && found, "realm_find_class");
    driver.cls = info.key;
    driver.props.resize(props.size());
    size_t n = 0;
    check(realm_get_class_properties(driver.realm.get(), info.key, driver.props.data(), props.size(), &n) && n == props.size(),
          "realm_get_class_properties");
    driver.run(operations);
    dump(driver.realm.get());
    check(realm_close(driver.realm.get()), "realm_close");
    return 0;
}

} // namespace

int main(int argc, char** argv)
{
    realm_set_log_level(RLM_LOG_LEVEL_OFF);
    if (argc == 5 && std::strcmp(argv[1], "run") == 0)
        return run(std::strtoull(argv[2], nullptr, 10), std::strtoull(argv[3], nullptr, 10), argv[4]);
    if (argc == 3 && std::strcmp(argv[1], "dump") == 0)
        return dump_file(argv[2]);
    std::fprintf(stderr, "usage: collections_probe run <seed> <operations> <new.realm>\n"
                         "       collections_probe dump <file.realm>\n");
    return 2;
}
