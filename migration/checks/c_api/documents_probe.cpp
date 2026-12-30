// Drives documents through the public C API only: JSON, nested and embedded values, changes of the schema, full text
// search, and the merge of one file into another.
//
//   documents_probe run <seed> <operations> <new.realm>   random operations, prints the outcome of each
//   documents_probe dump <file.realm>                     prints the whole content of a file
//
// It has two files with the same classes but other objects. It works on one, swaps them, and copies the objects of one
// into the other. A few runs keep the realm in memory. For how it is used see `api-check` in the Makefile.

#include "probe.hpp"

namespace {

struct Free {
    void operator()(char* p) const
    {
        realm_free(p);
    }
};

const char* const WORDS[] = {"red", "green", "blue", "Redwood", "greenhouse", "caf\xc3\xa9", "CAFE", "a", "x1", "bluebell", "red-green", "sea"};

struct Driver {
    Random random;
    Values values{random};
    std::string path;
    std::string files[2];
    /// Which of the two is open.
    int current = 0;
    bool in_memory;
    /// Whether migrations change if a property can be null. That leaves a gap between the columns. If a list, set or
    /// dictionary follows it, and a copy then links to an object that is not there yet, C++ writes outside of the array of
    /// a node. So such a run has no merges.
    bool changes_nulls;
    bool logs = false;
    /// Each merge makes the lists in mixed properties longer, because C++ adds the elements to those that are there.
    int merges = 8;
    /// The properties of the documents. The ones after `fixed` change in migrations.
    std::vector<Property> props;
    size_t fixed = 0;
    uint64_t version = 1;
    /// The version of the schema in each file.
    uint64_t versions[2] = {0, 0};
    Ptr<realm_t> realm;
    realm_class_key_t document = 0, embedded = 0, inner = 0, notes = 0;
    std::vector<realm_property_key_t> keys, embedded_keys, inner_keys, note_keys;

    Driver(uint64_t seed, const char* path)
        : random{seed}
        , path(path)
        , files{path, std::string(path) + ".other"}
        , in_memory(random.one_in(8))
        , changes_nulls(random.one_in(3))
    {
        for (auto& file : files)
            realm_delete_files(file.c_str(), nullptr);
        if (in_memory)
            files[0] += ".memory";
        auto add = [&](const char* name, realm_property_type_e type, realm_collection_type_e collection, int flags, const char* target = "") {
            props.push_back({name, type, collection, flags, target});
        };
        add("_id", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_PRIMARY_KEY);
        add("text", RLM_PROPERTY_TYPE_STRING, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_FULLTEXT_INDEXED);
        add("any", RLM_PROPERTY_TYPE_MIXED, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE);
        add("one", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, "E");
        add("many", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_LIST, 0, "E");
        add("named", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_DICTIONARY, RLM_PROPERTY_NULLABLE, "E");
        add("link", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, "D");
        add("links", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_LIST, 0, "D");
        add("link_set", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_SET, 0, "D");
        add("link_dict", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_DICTIONARY, RLM_PROPERTY_NULLABLE, "D");
        add("anys", RLM_PROPERTY_TYPE_MIXED, RLM_COLLECTION_TYPE_LIST, RLM_PROPERTY_NULLABLE);
        add("any_set", RLM_PROPERTY_TYPE_MIXED, RLM_COLLECTION_TYPE_SET, RLM_PROPERTY_NULLABLE);
        add("any_dict", RLM_PROPERTY_TYPE_MIXED, RLM_COLLECTION_TYPE_DICTIONARY, RLM_PROPERTY_NULLABLE);
        fixed = props.size();
        // The messages about objects have no times or addresses, unlike the others.
        realm_set_log_callback(
            [](realm_userdata_t, const char* category, realm_log_level_e level, const char* message) {
                if (std::strcmp(category, "Realm.Storage.Object") != 0)
                    return;
                // It starts with "DB: <number> Thread <number>: ".
                auto text = std::strstr(message, "Thread ");
                text = text ? std::strstr(text, ": ") : nullptr;
                std::printf("\n  {%d%s}", int(level), text ? text + 1 : message);
            },
            nullptr, nullptr);
        logs = random.one_in(8);
        if (logs)
            realm_set_log_level(RLM_LOG_LEVEL_ALL);
        for (int i = 0; i < 8; ++i)
            props.push_back(changing_property("v" + std::to_string(i)));
        open();
    }

    Property changing_property(std::string name)
    {
        static constexpr realm_collection_type_e collections[] = {RLM_COLLECTION_TYPE_NONE, RLM_COLLECTION_TYPE_LIST,
                                                                  RLM_COLLECTION_TYPE_SET, RLM_COLLECTION_TYPE_DICTIONARY};
        auto type = KINDS[random.below(10)].type;
        auto collection = collections[random.one_in(2) ? 0 : random.below(4)];
        // Not random, so that a change of this alone happens only where `migrate` allows it.
        int flags = (int(type) / 2 + int(collection)) % 2 ? RLM_PROPERTY_NULLABLE : 0;
        return {std::move(name), type, collection, flags, ""};
    }

    static bool can_have_index(const Property& p)
    {
        return p.collection == RLM_COLLECTION_TYPE_NONE &&
               (p.type == RLM_PROPERTY_TYPE_INT || p.type == RLM_PROPERTY_TYPE_BOOL || p.type == RLM_PROPERTY_TYPE_STRING ||
                p.type == RLM_PROPERTY_TYPE_TIMESTAMP || p.type == RLM_PROPERTY_TYPE_OBJECT_ID || p.type == RLM_PROPERTY_TYPE_UUID);
    }

    Ptr<realm_schema_t> make_schema()
    {
        std::vector<realm_property_info_t> infos;
        for (auto& p : props)
            infos.push_back({p.name.c_str(), "", p.type, p.collection, p.target, "", 0, p.flags});
        const realm_property_info_t embedded[] = {
            {"n", "", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, "", "", 0, 0},
            {"any", "", RLM_PROPERTY_TYPE_MIXED, RLM_COLLECTION_TYPE_NONE, "", "", 0, RLM_PROPERTY_NULLABLE},
            {"one", "", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_NONE, "F", "", 0, RLM_PROPERTY_NULLABLE},
            {"many", "", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_LIST, "F", "", 0, 0},
            {"link", "", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_NONE, "D", "", 0, RLM_PROPERTY_NULLABLE},
        };
        // Embedded objects cannot have some of their own class.
        const realm_property_info_t inner[] = {
            {"n", "", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, "", "", 0, 0},
            {"any", "", RLM_PROPERTY_TYPE_MIXED, RLM_COLLECTION_TYPE_NONE, "", "", 0, RLM_PROPERTY_NULLABLE},
            {"link", "", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_NONE, "D", "", 0, RLM_PROPERTY_NULLABLE},
        };
        const realm_property_info_t note[] = {
            {"_id", "", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, "", "", 0, RLM_PROPERTY_PRIMARY_KEY},
            {"any", "", RLM_PROPERTY_TYPE_MIXED, RLM_COLLECTION_TYPE_NONE, "", "", 0, RLM_PROPERTY_NULLABLE},
        };
        const realm_class_info_t classes[] = {{"D", "_id", infos.size(), 0, 0, RLM_CLASS_NORMAL},
                                              {"E", "", std::size(embedded), 0, 0, RLM_CLASS_EMBEDDED},
                                              {"F", "", std::size(inner), 0, 0, RLM_CLASS_EMBEDDED},
                                              {"N", "_id", std::size(note), 0, 0, RLM_CLASS_NORMAL}};
        const realm_property_info_t* lists[] = {infos.data(), embedded, inner, note};
        auto schema = own(realm_schema_new(classes, 4, lists));
        check(bool(schema), "realm_schema_new");
        return schema;
    }

    void open()
    {
        auto config = make_config(files[current].c_str(), RLM_SCHEMA_MODE_AUTOMATIC);
        auto schema = make_schema();
        realm_config_set_schema(config.get(), schema.get());
        realm_config_set_schema_version(config.get(), version);
        realm_config_set_in_memory(config.get(), in_memory);
        realm = own(realm_open(config.get()));
        check(bool(realm), "realm_open");
        versions[current] = version;
        std::vector<std::string> names;
        for (auto& p : props)
            names.push_back(p.name);
        find_keys("D", names, document, keys);
        find_keys("E", {"n", "any", "one", "many", "link"}, embedded, embedded_keys);
        find_keys("F", {"n", "any", "link"}, inner, inner_keys);
        find_keys("N", {"_id", "any"}, notes, note_keys);
    }

    /// A property that changed its type moves to the end of the class, so this looks for the names.
    void find_keys(const char* name, const std::vector<std::string>& names, realm_class_key_t& cls, std::vector<realm_property_key_t>& keys)
    {
        bool found = false;
        realm_class_info_t info{};
        check(realm_find_class(realm.get(), name, &found, &info) && found, "realm_find_class");
        cls = info.key;
        keys.clear();
        for (auto& p : names) {
            realm_property_info_t property{};
            check(realm_find_property(realm.get(), cls, p.c_str(), &found, &property) && found, "realm_find_property");
            keys.push_back(property.key);
        }
    }

    void report(bool ok)
    {
        if (ok)
            std::printf(" ok");
        else
            print_error();
    }

    // ---- JSON ----

    std::string json_string()
    {
        static const char* const parts[] = {"a", "key", " ", "\\n", "\\\"", "\\\\", "\\/", "\\u00e9", "\\ud83d\\ude00", "\xc3\xa9",
                                            "\xe2\x82\xac", "\xf0\x9f\x98\x80", "\\b\\f\\r\\t", "x.y", "$", "0123456789abcdef", "\\u0041", "\\u20AC"};
        static const char* const wrong[] = {"\\x", "\\u12", "\\ud83d", "\\ude00", "\xff", "\xc3", "\x01", "\n", "\xe2\x82", "\xed\xa0\x80", "\\ud83dx"};
        std::string text = "\"";
        for (size_t n = random.below(5); n > 0; --n)
            text += random.one_in(150) ? wrong[random.below(std::size(wrong))] : parts[random.below(std::size(parts))];
        return text + "\"";
    }

    std::string json(int depth)
    {
        static const char* const numbers[] = {"0", "-0", "1", "-1", "127", "-129", "65536", "2147483648", "9223372036854775807",
                                              "9223372036854775808", "18446744073709551615", "18446744073709551616", "-9223372036854775808", "-9223372036854775809",
                                              "0.5", "-2.25e3", "1e2", "1E-3", "1e400", "1.7976931348623157e308", "0.1", "123456789.125", "4e+2"};
        static const char* const wrong[] = {"", "01", "1.", "-", "1e", "tru", "nul", "falsy", "NaN", ".5", "+1", "'a'", "{1:2}", "[1,]", "{\"a\"}", "[1 2]", "1e+", "/"};
        static const char* const spaces[] = {"", "", "", " ", "\n", "\t ", "\r\n"};
        std::string space = spaces[random.below(std::size(spaces))];
        switch (random.below(depth > 0 ? 10 : 6)) {
            case 0:
                return random.one_in(30) ? wrong[random.below(std::size(wrong))] : "null";
            case 1:
                return random.one_in(2) ? "true" : "false";
            case 2:
            case 3:
                return numbers[random.below(std::size(numbers))];
            case 4:
            case 5:
                return json_string();
            case 6:
            case 7: {
                std::string text = "[" + space;
                for (size_t n = random.below(5), i = 0; i < n; ++i)
                    text += (i ? "," + space : "") + json(depth - 1);
                return text + space + "]";
            }
            default: {
                std::string text = "{" + space;
                for (size_t n = random.below(5), i = 0; i < n; ++i)
                    text += (i ? "," + space : "") + (random.one_in(2) ? json_string() : "\"" + std::string(1, char('a' + random.below(4))) + "\"") + space + ":" +
                            json(depth - 1);
                return text + "}" + space;
            }
        }
    }

    void set_json(realm_object_t* object, realm_property_key_t key, int depth)
    {
        auto text = random.one_in(40) ? json(0) + json(0) : json(depth);
        if (random.one_in(60))
            text = "\xef\xbb\xbf" + text;
        std::printf(" json ");
        print_bytes(text.data(), text.size());
        report(realm_set_json(object, key, text.c_str()));
    }

    // ---- Notes ----

    /// Notes have lists and dictionaries in a mixed property. In a node of a table with one of these, C++ keeps an array
    /// of keys that ends at the last of them, and it damages the memory when an object further back comes or goes. So
    /// the last note always gets a list, all notes fit in one node, and nothing links to a note, because a copy of the
    /// file makes the targets of links earlier.
    void change_note()
    {
        auto id = values.of(int64_t(random.below(100)));
        auto note = own(realm_object_get_or_create_with_primary_key(realm.get(), notes, id, nullptr));
        check(bool(note), "realm_object_get_or_create_with_primary_key");
        keep_last_note();
        std::printf(" note %" PRId64, id.integer);
        if (random.one_in(5)) {
            check(realm_object_delete(note.get()), "realm_object_delete");
            std::printf(" delete");
        }
        else if (random.one_in(5))
            report(realm_set_value(note.get(), note_keys[1], value(KINDS[random.below(10)].type), false));
        else
            set_json(note.get(), note_keys[1], 4);
        keep_last_note();
    }

    void keep_last_note()
    {
        size_t count = 0;
        check(realm_get_num_objects(realm.get(), notes, &count), "realm_get_num_objects");
        if (count == 0)
            return;
        auto all = own(realm_object_find_all(realm.get(), notes));
        auto last = own(realm_results_get_object(all.get(), count - 1));
        realm_value_t v{};
        check(bool(last) && realm_get_value(last.get(), note_keys[1], &v), "realm_get_value");
        if (v.type != RLM_TYPE_LIST && v.type != RLM_TYPE_DICTIONARY)
            check(bool(own(realm_set_list(last.get(), note_keys[1]))), "realm_set_list");
    }

    // ---- Documents ----

    size_t documents()
    {
        size_t count = 0;
        check(realm_get_num_objects(realm.get(), document, &count), "realm_get_num_objects");
        return count;
    }

    /// Null if there is no document.
    Ptr<realm_object_t> any_document()
    {
        size_t count = documents();
        if (count == 0)
            return nullptr;
        auto all = own(realm_object_find_all(realm.get(), document));
        auto object = own(realm_results_get_object(all.get(), random.below(count)));
        check(bool(object), "realm_results_get_object");
        return object;
    }

    realm_value_t link()
    {
        auto object = any_document();
        if (!object)
            return values.null();
        realm_value_t v{};
        v.type = RLM_TYPE_LINK;
        v.link = realm_object_as_link(object.get());
        return v;
    }

    std::string words()
    {
        std::string text;
        for (size_t n = random.below(random.one_in(10) ? 60 : 6); n > 0; --n)
            text += std::string(WORDS[random.below(std::size(WORDS))]) + (random.one_in(5) ? ", " : " ");
        return text;
    }

    realm_value_t value(const Property& p)
    {
        if (p.flags & RLM_PROPERTY_NULLABLE && random.one_in(4))
            return values.null();
        if (p.type == RLM_PROPERTY_TYPE_MIXED)
            return value(KINDS[random.below(10)].type);
        return value(p.type);
    }

    realm_value_t value(realm_property_type_e type)
    {
        auto v = values.get(type);
        // C++ reads memory before an array when it logs a byte from 0x80.
        while (logs && type == RLM_PROPERTY_TYPE_BINARY && v.binary.size > 0 && v.binary.data[0] >= 0x80)
            v = values.get(type);
        return v;
    }

    void create()
    {
        size_t n = 1 + random.below(random.one_in(10) ? 150 : 8);
        for (size_t i = 0; i < n; ++i) {
            bool created = false;
            auto object = own(realm_object_get_or_create_with_primary_key(
                realm.get(), document, values.of(int64_t(random.below(random.one_in(3) ? 200 : 30))), &created));
            check(bool(object), "realm_object_get_or_create_with_primary_key");
            auto text = words();
            check(realm_set_value(object.get(), keys[1], values.of(text), false), "realm_set_value");
        }
        std::printf(" create, now %zu", documents());
    }

    void change()
    {
        auto object = any_document();
        if (!object)
            return;
        size_t c = 1 + random.below(props.size() - 1);
        auto& p = props[c];
        std::printf(" %s of %" PRId64, p.name.c_str(), realm_object_get_key(object.get()));
        if (p.target == std::string("E")) {
            auto child = make_embedded(object.get(), p, keys[c]);
            if (child)
                change_embedded(child.get(), embedded_keys);
            return;
        }
        if (p.collection != RLM_COLLECTION_TYPE_NONE)
            return change_collection(object.get(), p, keys[c]);
        if (c == 1) {
            auto text = words();
            return report(realm_set_value(object.get(), keys[c], values.of(text), false));
        }
        if (p.type == RLM_PROPERTY_TYPE_MIXED && !random.one_in(4))
            return set_json(object.get(), keys[c], 0);
        report(realm_set_value(object.get(), keys[c], p.target[0] ? (random.one_in(4) ? values.null() : link()) : value(p), false));
    }

    /// A new embedded object, or one that is there. Null if it removes one.
    Ptr<realm_object_t> make_embedded(realm_object_t* object, const Property& p, realm_property_key_t key)
    {
        Ptr<realm_object_t> child;
        size_t size = 0;
        int what = int(random.below(6));
        if (p.collection == RLM_COLLECTION_TYPE_NONE) {
            if (what == 0) {
                std::printf(" null");
                check(realm_set_value(object, key, values.null(), false), "realm_set_value");
                return child;
            }
            if (what < 3)
                child = own(realm_get_linked_object(object, key));
            if (!child)
                child = own(realm_set_embedded(object, key));
        }
        else if (p.collection == RLM_COLLECTION_TYPE_LIST) {
            auto list = own(realm_get_list(object, key));
            check(realm_list_size(list.get(), &size), "realm_list_size");
            if (size == 0 || what > 3)
                child = own(realm_list_insert_embedded(list.get(), random.below(size + 1)));
            else if (what == 0) {
                std::printf(" erase");
                check(realm_list_erase(list.get(), random.below(size)), "realm_list_erase");
                return child;
            }
            else if (what == 1)
                child = own(realm_list_set_embedded(list.get(), random.below(size)));
            else if (what == 2) {
                std::printf(" move");
                check(realm_list_move(list.get(), random.below(size), random.below(size)), "realm_list_move");
                return child;
            }
            else
                child = own(realm_list_get_linked_object(list.get(), random.below(size)));
        }
        else {
            auto dictionary = own(realm_get_dictionary(object, key));
            char name = char('a' + random.below(5));
            realm_value_t k{};
            k.type = RLM_TYPE_STRING;
            k.string = {&name, 1};
            if (what == 0) {
                bool erased = false;
                check(realm_dictionary_erase(dictionary.get(), k, &erased), "realm_dictionary_erase");
                std::printf(" erase %c %d", name, erased);
                return child;
            }
            if (what < 3)
                child = own(realm_dictionary_get_linked_object(dictionary.get(), k));
            realm_clear_last_error();
            if (!child)
                child = own(realm_dictionary_insert_embedded(dictionary.get(), k));
        }
        if (!child)
            fail("an embedded object");
        return child;
    }

    void change_embedded(realm_object_t* object, const std::vector<realm_property_key_t>& keys)
    {
        std::printf(" [%" PRId64, realm_object_get_key(object));
        size_t c = random.below(keys.size());
        if (c == 0)
            check(realm_set_value(object, keys[c], values.get(RLM_PROPERTY_TYPE_INT), false), "realm_set_value");
        else if (c == 1)
            set_json(object, keys[c], 0);
        else if (c == keys.size() - 1)
            check(realm_set_value(object, keys[c], link(), false), "realm_set_value");
        else {
            Property p{"", RLM_PROPERTY_TYPE_OBJECT, c == 2 ? RLM_COLLECTION_TYPE_NONE : RLM_COLLECTION_TYPE_LIST, 0, "F"};
            if (auto child = make_embedded(object, p, keys[c]))
                change_embedded(child.get(), inner_keys);
        }
        std::printf("]");
        realm_object_t* parent = nullptr;
        realm_class_key_t parent_class = 0;
        // The object can be gone, if a child replaced it.
        if (realm_object_is_valid(object)) {
            check(realm_object_get_parent(object, &parent, &parent_class), "realm_object_get_parent");
            auto owned = own(parent);
            std::printf(" in %u:%" PRId64, parent_class, realm_object_get_key(parent));
        }
    }

    void change_collection(realm_object_t* object, const Property& p, realm_property_key_t key)
    {
        size_t n = 1 + random.below(random.one_in(10) ? 80 : 5), size = 0;
        bool is_link = p.target[0], removes = random.one_in(4), nested = p.type == RLM_PROPERTY_TYPE_MIXED && random.one_in(3);
        if (is_link && documents() == 0)
            return;
        auto next = [&] {
            return is_link ? link() : value(p);
        };
        if (p.collection == RLM_COLLECTION_TYPE_LIST) {
            auto list = own(realm_get_list(object, key));
            check(realm_list_size(list.get(), &size), "realm_list_size");
            for (size_t i = 0; i < n; ++i) {
                if (removes && size > 0)
                    check(realm_list_erase(list.get(), random.below(size--)), "realm_list_erase");
                else if (nested) {
                    auto child = own(realm_list_insert_list(list.get(), random.below(++size)));
                    check(bool(child) && realm_list_insert(child.get(), 0, next()), "realm_list_insert_list");
                }
                else
                    check(realm_list_insert(list.get(), random.below(++size), next()), "realm_list_insert");
            }
        }
        else if (p.collection == RLM_COLLECTION_TYPE_SET) {
            auto set = own(realm_get_set(object, key));
            for (size_t i = 0; i < n; ++i)
                check(removes ? realm_set_erase(set.get(), next(), nullptr) : realm_set_insert(set.get(), next(), nullptr, nullptr), "a change of a set");
            check(realm_set_size(set.get(), &size), "realm_set_size");
        }
        else {
            auto dictionary = own(realm_get_dictionary(object, key));
            for (size_t i = 0; i < n; ++i) {
                auto name = "k" + std::to_string(random.below(n > 5 ? 200 : 6));
                realm_value_t k{};
                k.type = RLM_TYPE_STRING;
                k.string = {name.data(), name.size()};
                if (removes)
                    check(realm_dictionary_erase(dictionary.get(), k, nullptr), "realm_dictionary_erase");
                else if (nested) {
                    auto child = own(realm_dictionary_insert_dictionary(dictionary.get(), k));
                    check(bool(child) && realm_dictionary_insert(child.get(), k, next(), nullptr, nullptr), "realm_dictionary_insert_dictionary");
                }
                else
                    check(realm_dictionary_insert(dictionary.get(), k, next(), nullptr, nullptr), "realm_dictionary_insert");
            }
            check(realm_dictionary_size(dictionary.get(), &size), "realm_dictionary_size");
        }
        std::printf(" %s, now %zu", removes ? "remove" : "add", size);
    }

    void remove()
    {
        for (size_t n = 1 + random.below(3); n > 0; --n) {
            auto object = any_document();
            if (!object)
                return;
            std::printf(" delete %" PRId64, realm_object_get_key(object.get()));
            check(realm_object_delete(object.get()), "realm_object_delete");
        }
    }

    void write()
    {
        std::printf("write");
        check(realm_begin_write(realm.get()), "realm_begin_write");
        do {
            size_t what = random.below(12);
            if (what == 0)
                remove();
            else if (what < 3)
                create();
            else if (what < 5)
                change_note();
            else
                change();
        } while (!random.one_in(6));
        if (random.one_in(10)) {
            check(realm_rollback(realm.get()), "realm_rollback");
            std::printf(" rollback");
        }
        else
            check(realm_commit(realm.get()), "realm_commit");
    }

    void read()
    {
        auto object = any_document();
        if (!object)
            return;
        auto text = std::unique_ptr<char, Free>(realm_object_to_string(object.get()));
        check(bool(text), "realm_object_to_string");
        std::printf("read %s", text.get());
    }

    void search()
    {
        std::string terms;
        for (size_t n = 1 + random.below(3); n > 0; --n) {
            std::string word = WORDS[random.below(std::size(WORDS))];
            if (random.one_in(4))
                word = "-" + word;
            if (random.one_in(4))
                word = word.substr(0, 3) + "*";
            terms += word + " ";
        }
        std::printf("search %s", terms.c_str());
        auto v = values.of(terms);
        realm_query_arg_t arg{1, false, &v};
        auto query = own(realm_query_parse(realm.get(), document, "text TEXT $0", 1, &arg));
        if (!query)
            return print_error();
        auto found = own(realm_query_find_all(query.get()));
        size_t count = 0;
        if (!found || !realm_results_count(found.get(), &count))
            return print_error();
        std::printf(" %zu", count);
        for (size_t i = 0; i < std::min<size_t>(count, 20); ++i)
            std::printf(" %" PRId64, realm_object_get_key(own(realm_results_get_object(found.get(), i)).get()));
    }

    // ---- Files ----

    void close()
    {
        check(realm_close(realm.get()), "realm_close");
        realm.reset();
    }

    void swap()
    {
        close();
        current = 1 - current;
        open();
        std::printf("swap to %d with %zu", current, documents());
    }

    /// Copies the documents of this file into the other one, object by object.
    void merge()
    {
        // With another schema the merge has nothing to copy to.
        if (versions[0] != versions[1] || changes_nulls || merges == 0)
            return;
        --merges;
        std::printf("merge");
        // The C++ code cannot make a scheduler of its own on Linux, so not `realm_convert_with_path`.
        auto config = make_config(files[1 - current].c_str(), RLM_SCHEMA_MODE_AUTOMATIC);
        auto schema = make_schema();
        realm_config_set_schema(config.get(), schema.get());
        realm_config_set_schema_version(config.get(), version);
        report(realm_convert_with_config(realm.get(), config.get(), true));
        swap();
        check(realm_begin_write(realm.get()), "realm_begin_write");
        keep_last_note();
        check(realm_commit(realm.get()), "realm_commit");
    }

    void migrate()
    {
        std::printf("migrate");
        for (size_t n = 1 + random.below(3); n > 0; --n) {
            // C++ cannot change the type of a property together with its index, or whether it can be null.
            size_t i = random.below(props.size() - fixed);
            auto& p = props[fixed + i];
            if (i % 3 == 0)
                p = changing_property(p.name);
            else if (i % 3 == 1 && can_have_index(p))
                p.flags ^= RLM_PROPERTY_INDEXED;
            // C++ takes the elements of a set or dictionary for plain values, and damages the memory.
            else if (i % 3 == 2 && changes_nulls && (p.collection == RLM_COLLECTION_TYPE_NONE || p.collection == RLM_COLLECTION_TYPE_LIST))
                p.flags ^= RLM_PROPERTY_NULLABLE;
            std::printf(" %s %d/%d/%d", p.name.c_str(), int(p.type), int(p.collection), p.flags);
        }
        // Never a new full text index: C++ makes one of the other kind then, and damages the memory at the next change.
        if (random.one_in(12)) {
            props[1].flags = 0;
            std::printf(" text 0");
        }
        ++version;
        close();
        open();
    }

    void step()
    {
        switch (random.below(16)) {
            case 0:
                if (!in_memory)
                    swap();
                break;
            case 1:
            case 2:
                if (!in_memory)
                    merge();
                break;
            case 3:
                if (!in_memory)
                    migrate();
                break;
            case 4:
            case 5:
                search();
                break;
            case 6:
            case 7:
            case 8:
                read();
                break;
            default:
                write();
        }
        std::printf("\n");
    }

    void run(size_t steps)
    {
        for (size_t i = 0; i < steps; ++i)
            step();
        if (current == 1) {
            swap();
        }
        dump(realm.get());
        if (in_memory)
            check(realm_convert_with_path(realm.get(), path.c_str(), {nullptr, 0}, false), "realm_convert_with_path");
        close();
        if (versions[1] != 0)
            dump_file(files[1].c_str());
        realm_delete_files(files[1].c_str(), nullptr);
        if (in_memory)
            realm_delete_files(files[0].c_str(), nullptr);
    }
};

int run(uint64_t seed, size_t operations, const char* path)
{
    Driver driver(seed, path);
    driver.run(operations / 2);
    return 0;
}

} // namespace

int main(int argc, char** argv)
{
    return probe_main(argc, argv, run);
}
