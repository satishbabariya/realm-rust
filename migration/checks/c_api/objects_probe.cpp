// Drives objects through the public C API only.
//
//   objects_probe run <seed> <operations> <new.realm>   random operations, prints the outcome of each
//   objects_probe dump <file.realm>                     prints the whole content of a file
//
// It keeps a number of handles of objects of four classes, of two instances of the same realm and of a frozen one. It
// creates, finds, changes and deletes objects, copies and compares handles, sends them from one instance to another,
// and has callbacks that print what changed. For how it is used see `api-check` in the Makefile.

#include "probe.hpp"

namespace {

constexpr int CLASSES = 5;
constexpr const char* CLASS_NAMES[CLASSES] = {"I", "S", "N", "M", "E"};
/// The primary keys of the classes, `MIXED` where there is none.
constexpr realm_property_type_e KEYS[CLASSES] = {RLM_PROPERTY_TYPE_INT, RLM_PROPERTY_TYPE_STRING, RLM_PROPERTY_TYPE_MIXED,
                                                 RLM_PROPERTY_TYPE_OBJECT_ID, RLM_PROPERTY_TYPE_MIXED};
/// `M` has a property of any type with links and collections. Its objects are not deleted, see `collections_probe`.
constexpr int NOT_DELETED = 3;
constexpr int EMBEDDED = 4;

struct Handle {
    int realm;
    int cls;
    Ptr<realm_object_t> object;
};

realm_property_info_t property(const char* name, realm_property_type_e type, int flags = 0, const char* target = "",
                               realm_collection_type_e collection = RLM_COLLECTION_TYPE_NONE, const char* origin = "")
{
    return {name, "", type, collection, target, origin, 0, flags};
}

Ptr<realm_schema_t> make_object_schema()
{
    constexpr int null = RLM_PROPERTY_NULLABLE;
    constexpr int primary = RLM_PROPERTY_PRIMARY_KEY;
    auto object = [](const char* name, const char* target) {
        return property(name, RLM_PROPERTY_TYPE_OBJECT, null, target);
    };
    std::vector<realm_property_info_t> classes[CLASSES] = {
        {property("_id", KEYS[0], primary), object("link", "I"), object("other", "S"), object("embedded", "E"),
         property("backs", RLM_PROPERTY_TYPE_LINKING_OBJECTS, 0, "S", RLM_COLLECTION_TYPE_LIST, "link"),
         property("ints", RLM_PROPERTY_TYPE_INT, 0, "", RLM_COLLECTION_TYPE_LIST),
         property("indexed", RLM_PROPERTY_TYPE_STRING, null | RLM_PROPERTY_INDEXED)},
        {property("_id", KEYS[1], primary | null), object("link", "I"), property("n", RLM_PROPERTY_TYPE_INT),
         property("text", RLM_PROPERTY_TYPE_STRING)},
        {object("embedded", "E"), object("link", "N"), property("any", RLM_PROPERTY_TYPE_MIXED, null)},
        {property("_id", KEYS[3], primary), property("any", RLM_PROPERTY_TYPE_MIXED, null)},
        {property("n", RLM_PROPERTY_TYPE_INT), object("link", "I")},
    };
    std::deque<std::string> names;
    for (auto& kind : KINDS) {
        if (kind.type == RLM_PROPERTY_TYPE_OBJECT || kind.type == RLM_PROPERTY_TYPE_MIXED)
            continue;
        for (int nullable : {0, null}) {
            names.push_back(std::string(kind.name) + (nullable ? "_null" : ""));
            classes[2].push_back(property(names.back().c_str(), kind.type, nullable));
        }
    }
    realm_class_info_t infos[CLASSES];
    const realm_property_info_t* lists[CLASSES];
    for (int c = 0; c < CLASSES; ++c) {
        size_t computed = c == 0 ? 1 : 0;
        // Computed properties come last.
        std::stable_partition(classes[c].begin(), classes[c].end(),
                              [](auto& p) { return p.type != RLM_PROPERTY_TYPE_LINKING_OBJECTS; });
        infos[c] = {CLASS_NAMES[c], KEYS[c] == RLM_PROPERTY_TYPE_MIXED ? "" : "_id", classes[c].size() - computed,
                    computed, 0, c == EMBEDDED ? RLM_CLASS_EMBEDDED : RLM_CLASS_NORMAL};
        lists[c] = classes[c].data();
    }
    auto schema = own(realm_schema_new(infos, CLASSES, lists));
    check(bool(schema), "realm_schema_new");
    return schema;
}

/// The user data of a callback is its number.
void on_object(realm_userdata_t number, const realm_object_changes_t* changes)
{
    size_t n = realm_object_changes_get_num_modified_properties(changes);
    std::vector<realm_property_key_t> keys(n + 1);
    size_t written = realm_object_changes_get_modified_properties(changes, keys.data(), n);
    std::printf("    callback %zu: deleted %d modified %zu", *static_cast<size_t*>(number),
                realm_object_changes_is_deleted(changes), n);
    std::sort(keys.begin(), keys.begin() + written);
    for (size_t i = 0; i < written; ++i)
        std::printf(" %" PRId64, keys[i]);
    std::printf("\n");
}

void free_number(realm_userdata_t number)
{
    std::printf("    freed %zu\n", *static_cast<size_t*>(number));
    delete static_cast<size_t*>(number);
}

struct Driver {
    Random random;
    Values values{random};
    Ptr<realm_t> realms[3];
    realm_class_key_t classes[CLASSES]{};
    std::vector<realm_property_info_t> props[CLASSES];
    std::deque<Handle> handles;
    std::deque<Ptr<realm_notification_token_t>> tokens;
    size_t callbacks = 0;
    /// A mixed property has had a list or dictionary.
    bool nested = false;

    explicit Driver(uint64_t seed)
        : random{seed}
    {
        // `value_for` makes the links.
        values.links.push_back(values.null());
    }

    realm_t* realm(int ndx) const
    {
        return realms[ndx].get();
    }

    void report(bool ok)
    {
        if (ok)
            std::printf(" ok");
        else
            print_error();
    }

    void name(const Handle& h)
    {
        std::printf(" %s@%d#%" PRId64, CLASS_NAMES[h.cls], h.realm, realm_object_get_key(h.object.get()));
    }

    void print(const Handle& h)
    {
        name(h);
        bool valid = realm_object_is_valid(h.object.get());
        std::printf(" valid %d", valid);
        if (!valid)
            return;
        auto link = realm_object_as_link(h.object.get());
        std::printf(" frozen %d table %u link %u:%" PRId64, realm_is_frozen(h.object.get()),
                    realm_object_get_table(h.object.get()), link.target_table, link.target);
    }

    bool valid(const Handle& h)
    {
        return realm_object_is_valid(h.object.get());
    }

    Handle& any()
    {
        return handles[random.below(handles.size())];
    }

    /// Prints the outcome of a call that gives an object, and keeps it.
    void result(int realm, int cls, realm_object_t* object)
    {
        Handle h{realm, cls, own(object)};
        if (!object) {
            print_error();
            return;
        }
        print(h);
        // A reference to a deleted object gives a handle without a realm, which the C++ code does not check.
        if (!valid(h))
            return;
        handles.push_back(std::move(h));
        if (handles.size() > 16)
            handles.pop_front();
    }

    /// The key of an object that exists or existed, or null.
    realm_value_t key_for(int cls)
    {
        if (random.one_in(30))
            return values.get(RLM_PROPERTY_TYPE_MIXED);
        if (random.one_in(12))
            return values.null();
        if (cls == 0)
            return values.of(int64_t(random.below(12)));
        return values.get(KEYS[cls]);
    }

    const realm_property_info_t& property_of(int cls)
    {
        return props[cls][random.below(props[cls].size())];
    }

    /// A value for a property. Links are to objects that exist, mostly of the right class.
    realm_value_t value_for(int cls, const realm_property_info_t& p)
    {
        bool link = p.type == RLM_PROPERTY_TYPE_OBJECT || (cls == NOT_DELETED && random.one_in(4)) || random.one_in(60);
        // A property of any type with a link in a class with deleted objects damages memory, see `collections_probe`.
        if (link && (p.type != RLM_PROPERTY_TYPE_MIXED || cls == NOT_DELETED)) {
            for (int tries = 0; tries < 4; ++tries) {
                auto& h = any();
                // A link to an object that is deleted later damages memory too.
                bool fits = p.type != RLM_PROPERTY_TYPE_OBJECT ? h.cls == NOT_DELETED : std::strcmp(CLASS_NAMES[h.cls], p.link_target) == 0;
                if (h.realm != 2 && valid(h) && h.cls != EMBEDDED && (fits || (p.type == RLM_PROPERTY_TYPE_OBJECT && random.one_in(10)))) {
                    realm_value_t v{};
                    v.type = RLM_TYPE_LINK;
                    v.link = realm_object_as_link(h.object.get());
                    return v;
                }
            }
            return values.null();
        }
        return values.any_for(p.type == RLM_PROPERTY_TYPE_OBJECT ? RLM_PROPERTY_TYPE_INT : p.type);
    }

    // ---- Reads ----

    void find()
    {
        int r = int(random.below(realms[2] ? 3 : 2));
        int cls = int(random.below(CLASSES));
        std::printf("find %s@%d", CLASS_NAMES[cls], r);
        if (KEYS[cls] == RLM_PROPERTY_TYPE_MIXED || random.one_in(4)) {
            auto all = own(realm_object_find_all(realm(r), classes[cls]));
            check(bool(all), "realm_object_find_all");
            size_t count = 0;
            check(realm_results_count(all.get(), &count), "realm_results_count");
            size_t ndx = random.below(count + 1);
            std::printf(" %zu of %zu:", ndx, count);
            result(r, cls, realm_results_get_object(all.get(), ndx));
        }
        else if (random.one_in(12)) {
            int64_t key = int64_t(random.below(10));
            std::printf(" key %" PRId64 ":", key);
            result(r, cls, realm_get_object(realm(r), classes[cls], key));
        }
        else {
            auto key = key_for(cls);
            bool found = false;
            std::printf(" primary key ");
            print_value(key);
            std::printf(":");
            auto object = realm_object_find_with_primary_key(realm(r), classes[cls], key, &found);
            std::printf(" found %d", found);
            if (object)
                result(r, cls, object);
            else
                std::printf(" none"), realm_clear_last_error();
        }
        std::printf("\n");
    }

    void read()
    {
        auto& h = any();
        std::printf("read");
        print(h);
        std::vector<realm_property_key_t> keys;
        for (size_t n = random.below(4); n > 0; --n) {
            // Reading the value of a property with backlinks crashes the C++ code.
            auto& p = property_of(h.cls);
            if (p.type != RLM_PROPERTY_TYPE_LINKING_OBJECTS)
                keys.push_back(p.key);
        }
        for (auto& p : props[h.cls]) {
            if (p.type == RLM_PROPERTY_TYPE_LINKING_OBJECTS)
                continue;
            std::printf("\n  %s:", p.name);
            if (valid(h)) {
                print_property(h.object.get(), p);
            }
            else {
                realm_value_t v{};
                report(realm_get_value(h.object.get(), p.key, &v));
                report(bool(own(realm_get_list(h.object.get(), p.key))));
                break;
            }
        }
        std::vector<realm_value_t> out(keys.size() + 1);
        std::printf("\n  values");
        for (auto key : keys)
            std::printf(" %" PRId64, key);
        std::printf(":");
        if (realm_get_values(h.object.get(), keys.size(), keys.data(), out.data())) {
            for (size_t i = 0; i < keys.size(); ++i) {
                std::printf(" ");
                print_value(out[i]);
            }
        }
        else {
            print_error();
        }
        std::printf("\n  string:");
        if (char* s = realm_object_to_string(h.object.get())) {
            std::printf(" ");
            print_bytes(s, std::strlen(s));
            realm_free(s);
        }
        else {
            print_error();
        }
        std::printf("\n");
    }

    void linked()
    {
        auto& h = any();
        std::printf("linked");
        name(h);
        if (h.cls == EMBEDDED && random.one_in(2)) {
            realm_object_t* parent = nullptr;
            realm_class_key_t cls = 0;
            std::printf(" parent:");
            if (!valid(h)) {
                std::printf(" not valid\n");
                return;
            }
            if (!realm_object_get_parent(h.object.get(), &parent, &cls)) {
                print_error();
            }
            else {
                int ndx = int(std::find(classes, classes + CLASSES, cls) - classes);
                result(h.realm, ndx, parent);
            }
            std::printf("\n");
            return;
        }
        auto& p = property_of(h.cls);
        std::printf(" %s:", p.name);
        // A property of another type is not checked in the C++ code.
        if (p.type != RLM_PROPERTY_TYPE_OBJECT) {
            std::printf(" no link\n");
            return;
        }
        int cls = int(std::find_if(CLASS_NAMES, CLASS_NAMES + CLASSES,
                                   [&](auto n) { return std::strcmp(n, p.link_target) == 0; }) - CLASS_NAMES);
        if (auto object = realm_get_linked_object(h.object.get(), p.key))
            result(h.realm, cls, object);
        else
            print_error();
        std::printf("\n");
    }

    // ---- Handles ----

    void copy()
    {
        auto& h = any();
        std::printf("clone");
        name(h);
        realm_object_t* c = static_cast<realm_object_t*>(realm_clone(h.object.get()));
        check(c, "realm_clone");
        std::printf(" equal %d", realm_equals(h.object.get(), c));
        result(h.realm, h.cls, c);
        std::printf("\n");
    }

    void compare()
    {
        std::printf("equal:");
        auto& a = any();
        for (auto& b : handles)
            std::printf(" %d%d", realm_equals(a.object.get(), b.object.get()), realm_equals(b.object.get(), a.object.get()));
        std::printf(" realm %d%d\n", realm_equals(a.object.get(), realm(0)), realm_equals(realm(0), a.object.get()));
    }

    void send()
    {
        auto& h = any();
        int to = int(random.below(2));
        std::printf("send");
        name(h);
        // The C++ code does not check this, and then crashes.
        if (!valid(h)) {
            std::printf(" not valid\n");
            return;
        }
        auto reference = own(realm_create_thread_safe_reference(h.object.get()));
        if (!reference) {
            print_error();
            std::printf("\n");
            return;
        }
        std::printf(" frozen %d equal %d%d to %d:", realm_is_frozen(reference.get()),
                    realm_equals(reference.get(), reference.get()), realm_equals(reference.get(), h.object.get()), to);
        if (random.one_in(4)) {
            report(bool(own(realm_clone(reference.get()))));
            report(bool(own(realm_list_from_thread_safe_reference(realm(to), reference.get()))));
            report(bool(own(realm_object_from_thread_safe_reference(realm(to), nullptr))));
        }
        result(to, h.cls, realm_object_from_thread_safe_reference(realm(to), reference.get()));
        std::printf("\n");
    }

    void resolve()
    {
        auto& h = any();
        int to = int(random.below(realms[2] ? 3 : 2));
        std::printf("resolve");
        name(h);
        std::printf(" in %d:", to);
        realm_object_t* resolved = nullptr;
        bool ok = realm_object_resolve_in(h.object.get(), realm(to), &resolved);
        report(ok);
        if (resolved)
            result(to, h.cls, resolved);
        std::printf("\n");
    }

    /// Copies the object that a handle has, as the bindings do that use the C++ library too.
    void native()
    {
        auto& h = any();
        std::printf("native");
        name(h);
        // The size of the C++ class. The function stops the process for another one.
        const size_t size = 0x68;
        const void* native = _realm_object_get_native_ptr(h.object.get());
        std::printf(" null %d", _realm_object_get_native_ptr(nullptr) == nullptr);
        realm_object_t* copy = _realm_object_from_native_copy(native, size);
        std::printf(" copy equal %d", realm_equals(copy, h.object.get()));
        realm_object_t* moved = _realm_object_from_native_move(const_cast<void*>(_realm_object_get_native_ptr(copy)), size);
        std::printf(" moved equal %d", realm_equals(moved, h.object.get()));
        realm_release(copy);
        result(h.realm, h.cls, moved);
        std::printf("\n");
    }

    void freeze()
    {
        std::printf("freeze\n");
        handles.erase(std::remove_if(handles.begin(), handles.end(), [](auto& h) { return h.realm == 2; }), handles.end());
        realms[2].reset(realm_freeze(realm(int(random.below(2)))));
        check(bool(realms[2]), "realm_freeze");
        // The frozen realm keeps its version only once something is read.
        size_t count = 0;
        check(realm_get_num_objects(realm(2), classes[0], &count), "realm_get_num_objects");
    }

    Ptr<realm_notification_token_t> add_callback(Handle& h, realm_key_path_array_t* paths)
    {
        auto number = new size_t(callbacks++);
        std::printf(" callback %zu for", *number);
        name(h);
        return own(realm_object_add_notification_callback(h.object.get(), number, free_number, paths, on_object));
    }

    void observe()
    {
        auto& h = any();
        Ptr<realm_key_path_array_t> paths;
        std::printf("observe");
        if (h.realm != 2 && random.one_in(2)) {
            static const std::vector<const char*> names[CLASSES] = {
                {"link.link", "other.n", "ints", "backs", "indexed", "embedded.n"},
                {"n", "link.embedded.*", "link.ints"},
                {"embedded", "int", "link.*", "string_null"},
                {"any", "*", "_id"},
                {"n", "link.embedded.n", "link._id"}};
            const char* chosen[3];
            size_t n = random.below(4);
            for (size_t i = 0; i < n; ++i) {
                chosen[i] = random.one_in(20) ? "nothing" : names[h.cls][random.below(names[h.cls].size())];
                std::printf(" %s", chosen[i]);
            }
            paths = own(realm_create_key_path_array(realm(h.realm), classes[h.cls], n, chosen));
            if (!paths)
                print_error();
        }
        auto token = add_callback(h, paths.get());
        report(bool(token));
        std::printf("\n");
        if (token)
            tokens.push_back(std::move(token));
        if (tokens.size() > 12)
            tokens.pop_front();
        if (random.one_in(6) && !tokens.empty())
            tokens.erase(tokens.begin() + random.below(tokens.size()));
        refresh();
    }

    void refresh()
    {
        for (int r : {0, 1}) {
            std::printf("  refresh %d\n", r);
            bool changed = false;
            if (realm_refresh(realm(r), &changed))
                std::printf("  changed %d\n", changed);
            else
                print_error(), std::printf("\n");
        }
    }

    // ---- Writes ----

    void create(int writer)
    {
        int cls = int(random.below(random.one_in(20) ? CLASSES : EMBEDDED));
        // With a list or dictionary in a mixed property, C++ can write the key of a new object outside of the array of
        // keys. The array then has what was in the memory before. `repairs_probe` does this with the port alone.
        if (cls == NOT_DELETED && nested)
            cls = 0;
        std::printf("  create %s", CLASS_NAMES[cls]);
        if (random.one_in(20) || KEYS[cls] == RLM_PROPERTY_TYPE_MIXED) {
            std::printf(":");
            // The C++ code aborts for an embedded object and creates one with no key elsewhere.
            if (cls == EMBEDDED)
                std::printf(" not possible");
            else
                result(writer, cls, realm_object_create(realm(writer), classes[cls]));
        }
        else {
            auto key = key_for(cls);
            std::printf(" ");
            print_value(key);
            std::printf(":");
            if (random.one_in(2)) {
                result(writer, cls, realm_object_create_with_primary_key(realm(writer), classes[cls], key));
            }
            else {
                bool created = false;
                auto object = realm_object_get_or_create_with_primary_key(realm(writer), classes[cls], key, &created);
                std::printf(" created %d", created);
                result(writer, cls, object);
            }
        }
        std::printf("\n");
    }

    void change(Handle& h)
    {
        auto object = h.object.get();
        auto& p = property_of(h.cls);
        std::printf("  change");
        name(h);
        if (random.one_in(12)) {
            size_t n = random.below(4);
            std::vector<realm_property_key_t> keys;
            std::vector<realm_value_t> list;
            for (size_t i = 0; i < n; ++i) {
                auto& q = property_of(h.cls);
                keys.push_back(q.key);
                list.push_back(value_for(h.cls, q));
                std::printf(" %s=", q.name);
                print_value(list.back());
            }
            report(realm_set_values(object, n, keys.data(), list.data(), random.one_in(2)));
        }
        else if (p.type == RLM_PROPERTY_TYPE_OBJECT && std::strcmp(p.link_target, "E") == 0 && !random.one_in(6)) {
            std::printf(" %s embedded:", p.name);
            result(h.realm, EMBEDDED, realm_set_embedded(object, p.key));
        }
        else if (p.type == RLM_PROPERTY_TYPE_INT && p.collection_type == RLM_COLLECTION_TYPE_NONE && random.one_in(3) &&
                 !(p.flags & RLM_PROPERTY_PRIMARY_KEY)) {
            int64_t n = values.integer();
            std::printf(" %s += %" PRId64, p.name, n);
            report(realm_object_add_int(object, p.key, n));
        }
        else if (h.cls == NOT_DELETED && p.type == RLM_PROPERTY_TYPE_MIXED && random.one_in(3) &&
                 (nested || random.one_in(10))) {
            nested = true;
            if (random.one_in(2)) {
                std::printf(" list");
                auto list = own(realm_set_list(object, p.key));
                report(bool(list));
                auto value = values.get(RLM_PROPERTY_TYPE_INT);
                report(list && realm_list_insert(list.get(), 0, value));
            }
            else {
                std::printf(" dictionary");
                auto dictionary = own(realm_set_dictionary(object, p.key));
                report(bool(dictionary));
                report(dictionary &&
                       realm_dictionary_insert(dictionary.get(), values.of(values.strings[8]), values.of(int64_t(1)), nullptr, nullptr));
            }
        }
        else if (p.collection_type == RLM_COLLECTION_TYPE_LIST && p.type == RLM_PROPERTY_TYPE_INT && !random.one_in(4)) {
            auto list = own(realm_get_list(object, p.key));
            std::printf(" %s", p.name);
            report(list && realm_list_insert(list.get(), 0, values.of(values.integer())));
        }
        else {
            auto value = value_for(h.cls, p);
            std::printf(" %s=", p.name);
            print_value(value);
            report(realm_set_value(object, p.key, value, random.one_in(2)));
        }
        std::printf("\n");
    }

    void write()
    {
        int writer = int(random.below(2));
        std::printf("write %d\n", writer);
        check(realm_begin_write(realm(writer)), "realm_begin_write");
        while (random.one_in(2) || handles.size() < 4)
            create(writer);
        for (size_t i = random.below(12); i > 0; --i) {
            auto& h = any();
            // A deleted object is an error. An object of another instance would be one too, but the C++ code can free
            // the old value before it finds that out.
            if (h.realm == writer)
                change(h);
        }
        if (random.one_in(3)) {
            auto& h = any();
            if (h.realm == writer && h.cls != NOT_DELETED) {
                std::printf("  delete");
                name(h);
                report(realm_object_delete(h.object.get()));
                std::printf("\n");
            }
        }
        if (random.one_in(10)) {
            std::printf("  copy before the end of the write\n");
            resolve();
            send();
        }
        if (random.one_in(12)) {
            std::printf("  rollback\n");
            check(realm_rollback(realm(writer)), "realm_rollback");
        }
        else {
            check(realm_commit(realm(writer)), "realm_commit");
        }
        refresh();
    }

    void run(size_t operations)
    {
        write();
        for (size_t i = 0; i < operations; ++i) {
            switch (random.below(20)) {
                case 0:
                case 1:
                case 2:
                    find();
                    break;
                case 3:
                case 4:
                    read();
                    break;
                case 5:
                case 6:
                    linked();
                    break;
                case 7:
                    copy();
                    break;
                case 8:
                    compare();
                    break;
                case 9:
                    send();
                    break;
                case 10:
                    resolve();
                    break;
                case 11:
                    native();
                    break;
                case 12:
                    if (random.one_in(4))
                        freeze();
                    break;
                case 13:
                case 14:
                    observe();
                    break;
                case 15: {
                    // An error. Only a number, see `write`.
                    std::printf("no write:");
                    auto& h = any();
                    name(h);
                    for (auto& p : props[h.cls]) {
                        if (std::strcmp(p.name, "n") == 0) {
                            report(realm_object_add_int(h.object.get(), p.key, 1));
                            report(realm_set_value(h.object.get(), p.key, values.of(int64_t(1)), false));
                        }
                    }
                    std::printf("\n");
                    break;
                }
                default:
                    write();
            }
            while (handles.size() < 4)
                write();
        }
        tokens.clear();
        handles.clear();
    }
};

int run(uint64_t seed, size_t operations, const char* path)
{
    realm_delete_files(path, nullptr);
    auto schema = make_object_schema();
    Driver driver(seed);
    for (int r : {0, 1}) {
        auto config = make_config(path, RLM_SCHEMA_MODE_AUTOMATIC);
        realm_config_set_schema(config.get(), schema.get());
        realm_config_set_schema_version(config.get(), 1);
        driver.realms[r].reset(realm_open(config.get()));
        check(bool(driver.realms[r]), "realm_open");
    }
    for (int c = 0; c < CLASSES; ++c) {
        bool found = false;
        realm_class_info_t info{};
        check(realm_find_class(driver.realm(0), CLASS_NAMES[c], &found, &info) && found, "realm_find_class");
        driver.classes[c] = info.key;
        size_t n = info.num_properties + info.num_computed_properties;
        driver.props[c].resize(n);
        check(realm_get_class_properties(driver.realm(0), info.key, driver.props[c].data(), n, &n),
              "realm_get_class_properties");
    }
    driver.run(operations);
    dump(driver.realm(0));
    for (auto& realm : driver.realms) {
        if (realm)
            check(realm_close(realm.get()), "realm_close");
    }
    return 0;
}

} // namespace

int main(int argc, char** argv)
{
    return probe_main(argc, argv, run);
}
