// What the probes of this directory have in common: values, a schema with a collection of each type, and how the
// content of a file is printed. It knows only the public C API.
#pragma once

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
#include <mutex>
#include <string>
#include <string_view>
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
        std::fprintf(stderr, "%s: %s\n", what, err.message);
    else
        std::fprintf(stderr, "%s\n", what);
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
                                       -2147483648LL, 2147483648LL,    INT64_MAX,  INT64_MIN,  1000000007, 42,       5,
                                       // They look like the numbers that mean null in an array of 64-bit integers (`with_null_of`).
                                       0x7ffd6ff22763, (1LL << 48) + 5};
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
[[maybe_unused]] std::vector<Property> make_properties()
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

[[maybe_unused]] Ptr<realm_schema_t> make_schema(const std::vector<Property>& props)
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

/// What the commits reserved in memory, which a debug message says for each. The size decides how much of the
/// file the commit moves to make it smaller, so a different one shows up in the file, but only sometimes.
struct Commits {
    std::mutex mutex;
    uint64_t count = 0;
    uint64_t size = 0;

    static void log(void* userdata, const char*, realm_log_level_e, const char* message)
    {
        constexpr std::string_view start = "Commit of size ";
        const char* found = std::strstr(message, start.data());
        if (!found)
            return;
        auto& commits = *static_cast<Commits*>(userdata);
        std::lock_guard lock(commits.mutex);
        ++commits.count;
        commits.size += std::strtoull(found + start.size(), nullptr, 10);
    }
};

/// The `main` of a probe. `run` does the random operations.
[[maybe_unused]] int probe_main(int argc, char** argv, int (*run)(uint64_t seed, size_t operations, const char* path))
{
    realm_set_log_level(RLM_LOG_LEVEL_OFF);
    if (argc == 5 && std::strcmp(argv[1], "run") == 0) {
        static Commits commits;
        realm_set_log_callback(Commits::log, &commits, nullptr);
        realm_set_log_level_category("Realm.Storage.Transaction", RLM_LOG_LEVEL_DEBUG);
        const int result = run(std::strtoull(argv[2], nullptr, 10), std::strtoull(argv[3], nullptr, 10), argv[4]);
        std::lock_guard lock(commits.mutex);
        std::printf("commits %llu of %llu bytes\n", (unsigned long long)commits.count, (unsigned long long)commits.size);
        return result;
    }
    if (argc == 3 && std::strcmp(argv[1], "dump") == 0)
        return dump_file(argv[2]);
    std::fprintf(stderr, "usage: run <seed> <operations> <new.realm>\n"
                         "       dump <file.realm>\n");
    return 2;
}

} // namespace
