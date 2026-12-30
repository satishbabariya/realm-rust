// Drives the handles of lists, sets and dictionaries through the public C API only.
//
//   handles_probe run <seed> <operations> <new.realm>   random operations, prints the outcome of each
//   handles_probe dump <file.realm>                     prints the whole content of a file
//
// It keeps a number of handles, of two instances of the same realm and of a frozen one. It copies and compares
// them, sends them from one instance to another, and has callbacks that print what changed. `collections_probe`
// is about what the collections do. For how both are used see `api-check` in the Makefile.

#include "probe.hpp"

namespace {

/// Which type of handle it is.
enum class Collection { list, set, dictionary };
constexpr const char* KIND_NAMES[] = {"list", "set", "dictionary"};

struct Handle {
    Collection kind;
    /// Which realm it belongs to: 0 and 1 are live, 2 is frozen.
    int realm;
    realm_property_type_e type;
    bool embedded;
    Ptr<void> handle;

    realm_list_t* list() const
    {
        return static_cast<realm_list_t*>(handle.get());
    }
    realm_set_t* set() const
    {
        return static_cast<realm_set_t*>(handle.get());
    }
    realm_dictionary_t* dictionary() const
    {
        return static_cast<realm_dictionary_t*>(handle.get());
    }
};

// ---- What changed ----

void print_indices(const char* name, const std::vector<size_t>& indices)
{
    if (indices.empty())
        return;
    std::printf(" %s", name);
    for (size_t i : indices)
        std::printf(" %zu", i);
}

void print_keys(const char* name, const std::vector<realm_value_t>& keys)
{
    if (keys.empty())
        return;
    std::printf(" %s", name);
    for (auto& key : keys) {
        std::printf(" ");
        print_value(key);
    }
}

/// The user data of a callback is its number.
void on_collection(realm_userdata_t number, const realm_collection_changes_t* changes)
{
    size_t del = 0, ins = 0, mod = 0, moves = 0, del_ranges = 0, ins_ranges = 0, mod_ranges = 0;
    bool cleared = false, deleted = false;
    realm_collection_changes_get_num_changes(changes, &del, &ins, &mod, &moves, &cleared, &deleted);
    realm_collection_changes_get_num_ranges(changes, &del_ranges, &ins_ranges, &mod_ranges, nullptr);
    std::vector<size_t> d(del), i(ins), m(mod), after(mod);
    std::vector<realm_collection_move_t> v(moves);
    realm_collection_changes_get_changes(changes, d.data(), del, i.data(), ins, m.data(), mod, after.data(), mod,
                                         v.data(), moves);
    std::printf("    callback %zu: ranges %zu %zu %zu cleared %d deleted %d", *static_cast<size_t*>(number), del_ranges,
                ins_ranges, mod_ranges, cleared, deleted);
    print_indices("del", d);
    print_indices("ins", i);
    print_indices("mod", m);
    print_indices("after", after);
    for (auto& move : v)
        std::printf(" move %zu>%zu", move.from, move.to);
    std::printf("\n");
}

void on_dictionary(realm_userdata_t number, const realm_dictionary_changes_t* changes)
{
    size_t del = 0, ins = 0, mod = 0;
    bool cleared = false, deleted = false;
    realm_dictionary_get_changes(changes, &del, &ins, &mod, &deleted);
    std::vector<realm_value_t> d(del), i(ins), m(mod);
    realm_dictionary_get_changed_keys(changes, d.data(), &del, i.data(), &ins, m.data(), &mod, &cleared);
    std::printf("    callback %zu: cleared %d deleted %d", *static_cast<size_t*>(number), cleared, deleted);
    print_keys("del", d);
    print_keys("ins", i);
    print_keys("mod", m);
    std::printf("\n");
}

void free_number(realm_userdata_t number)
{
    std::printf("    freed %zu\n", *static_cast<size_t*>(number));
    delete static_cast<size_t*>(number);
}

// ---- Random operations ----

struct Driver {
    Random random;
    Values values{random};
    Ptr<realm_t> realms[3];
    std::vector<realm_property_info_t> props;
    realm_class_key_t cls = 0;
    std::vector<int64_t> ids;
    int64_t next_id = 0;
    std::deque<Handle> handles;
    std::deque<Ptr<realm_notification_token_t>> tokens;
    size_t callbacks = 0;
    /// If objects are deleted in this run. Then the property of any type stays null, see `collections_probe`.
    bool deletes = random.one_in(2);

    explicit Driver(uint64_t seed)
        : random{seed}
    {
    }

    void report(bool ok)
    {
        if (ok)
            std::printf(" ok");
        else
            print_error();
    }

    realm_t* realm(int ndx) const
    {
        return realms[ndx].get();
    }

    Ptr<realm_object_t> object(int realm_ndx, int64_t id)
    {
        bool found = false;
        auto obj = own(realm_object_find_with_primary_key(realm(realm_ndx), cls, values.of(id), &found));
        if (!found)
            realm_clear_last_error();
        return obj;
    }

    void create_object(int writer)
    {
        auto obj = own(realm_object_create_with_primary_key(realm(writer), cls, values.of(next_id)));
        check(bool(obj), "realm_object_create_with_primary_key");
        ids.push_back(next_id++);
        realm_value_t link{};
        link.type = RLM_TYPE_LINK;
        link.link = {cls, realm_object_get_key(obj.get())};
        values.links.push_back(link);
    }

    void name(const Handle& h)
    {
        std::printf(" %s@%d", KIND_NAMES[int(h.kind)], h.realm);
    }

    bool valid(const Handle& h)
    {
        switch (h.kind) {
            case Collection::list:
                return realm_list_is_valid(h.list());
            case Collection::set:
                return realm_set_is_valid(h.set());
            default:
                return realm_dictionary_is_valid(h.dictionary());
        }
    }

    void print(const Handle& h)
    {
        name(h);
        std::printf(" valid %d", valid(h));
        // The C++ code crashes for a handle that a reference to a deleted object gave.
        if (valid(h))
            std::printf(" frozen %d", realm_is_frozen(h.handle.get()));
        if (h.kind == Collection::list)
            print_list(h.list(), 2);
        else if (h.kind == Collection::set)
            print_set(h.set());
        else
            print_dictionary(h.dictionary(), 2);
    }

    void keep(Handle h)
    {
        handles.push_back(std::move(h));
        if (handles.size() > 16)
            handles.pop_front();
    }

    Handle& any()
    {
        return handles[random.below(handles.size())];
    }

    /// A handle for a property of an object.
    void get()
    {
        int r = int(random.below(realms[2] ? 3 : 2));
        int64_t id = ids[random.below(ids.size())];
        auto& p = props[random.below(props.size())];
        auto obj = object(r, id);
        std::printf("get %s of %" PRId64 " @%d:", p.name, id, r);
        if (!obj) {
            std::printf(" no object\n");
            return;
        }
        Handle h{Collection::list, r, p.type, p.type == RLM_PROPERTY_TYPE_OBJECT && std::strcmp(p.link_target, "E") == 0, {}};
        // The C++ code takes the wrong kind for a property of a collection of any values, and then uses a list as a set.
        bool wrong = p.type != RLM_PROPERTY_TYPE_MIXED && random.one_in(20);
        auto kind = wrong ? realm_collection_type_e(random.below(4)) : p.collection_type;
        if (kind == RLM_COLLECTION_TYPE_SET) {
            h.kind = Collection::set;
            h.handle.reset(realm_get_set(obj.get(), p.key));
        }
        else if (kind == RLM_COLLECTION_TYPE_DICTIONARY) {
            h.kind = Collection::dictionary;
            h.handle.reset(realm_get_dictionary(obj.get(), p.key));
        }
        else {
            h.handle.reset(realm_get_list(obj.get(), p.key));
        }
        if (!h.handle) {
            print_error();
            std::printf("\n");
            return;
        }
        // The property of any type has no collection, or one of another kind.
        print(h);
        std::printf("\n");
        if (p.collection_type != RLM_COLLECTION_TYPE_NONE)
            keep(std::move(h));
    }

    void copy()
    {
        auto& h = any();
        std::printf("clone");
        name(h);
        Handle c{h.kind, h.realm, h.type, h.embedded, own(realm_clone(h.handle.get()))};
        check(bool(c.handle), "realm_clone");
        if (valid(h))
            std::printf(" equal %d", realm_equals(h.handle.get(), c.handle.get()));
        print(c);
        std::printf("\n");
        keep(std::move(c));
    }

    void compare()
    {
        std::printf("equal:");
        auto& a = any();
        for (auto& b : handles) {
            // Comparing an accessor that is not valid is an exception in a function that the C API calls without a
            // handler.
            if (valid(a) && valid(b))
                std::printf(" %d%d", realm_equals(a.handle.get(), b.handle.get()), realm_equals(b.handle.get(), a.handle.get()));
        }
        std::printf(" realm %d%d\n", realm_equals(a.handle.get(), realm(0)), realm_equals(realm(0), a.handle.get()));
    }

    Ptr<void> from_reference(Collection kind, realm_t* to, realm_thread_safe_reference_t* reference)
    {
        switch (kind) {
            case Collection::list:
                return own<void>(realm_list_from_thread_safe_reference(to, reference));
            case Collection::set:
                return own<void>(realm_set_from_thread_safe_reference(to, reference));
            default:
                return own<void>(realm_dictionary_from_thread_safe_reference(to, reference));
        }
    }

    void send()
    {
        auto& h = any();
        // Sending something to a frozen realm is not possible.
        int to = int(random.below(2));
        std::printf("send");
        name(h);
        auto reference = own(realm_create_thread_safe_reference(h.handle.get()));
        if (!reference) {
            print_error();
            std::printf("\n");
            return;
        }
        std::printf(" frozen %d equal %d%d", realm_is_frozen(reference.get()), realm_equals(reference.get(), reference.get()),
                    realm_equals(reference.get(), h.handle.get()));
        if (random.one_in(4)) {
            auto again = own(realm_clone(reference.get()));
            report(bool(again));
            auto second = own(realm_create_thread_safe_reference(reference.get()));
            report(bool(second));
        }
        Collection kind = random.one_in(5) ? Collection(random.below(3)) : h.kind;
        std::printf(" as %s to %d:", KIND_NAMES[int(kind)], to);
        Handle c{kind, to, h.type, h.embedded, from_reference(kind, realm(to), random.one_in(20) ? nullptr : reference.get())};
        if (!c.handle) {
            print_error();
            std::printf("\n");
            return;
        }
        print(c);
        std::printf("\n");
        if (valid(c))
            keep(std::move(c));
    }

    /// References of other types are not ones to a collection, and the other way around.
    void send_other()
    {
        std::printf("send other:");
        auto results = own(realm_object_find_all(realm(0), cls));
        for (const void* other : {static_cast<const void*>(results.get()), static_cast<const void*>(realm(0))}) {
            auto reference = own(realm_create_thread_safe_reference(other));
            check(bool(reference), "realm_create_thread_safe_reference");
            for (Collection kind : {Collection::list, Collection::set, Collection::dictionary})
                report(bool(from_reference(kind, realm(0), reference.get())));
        }
        auto& h = any();
        if (auto reference = own(realm_create_thread_safe_reference(h.handle.get()))) {
            report(bool(own(realm_results_from_thread_safe_reference(realm(0), reference.get()))));
            report(bool(own(realm_object_from_thread_safe_reference(realm(0), reference.get()))));
        }
        else {
            print_error();
        }
        std::printf("\n");
    }

    void resolve()
    {
        auto& h = any();
        int to = int(random.below(realms[2] ? 3 : 2));
        std::printf("resolve");
        name(h);
        std::printf(" in %d:", to);
        void* resolved = nullptr;
        bool ok = false;
        if (h.kind == Collection::list)
            ok = realm_list_resolve_in(h.list(), realm(to), reinterpret_cast<realm_list_t**>(&resolved));
        else if (h.kind == Collection::set)
            ok = realm_set_resolve_in(h.set(), realm(to), reinterpret_cast<realm_set_t**>(&resolved));
        else
            ok = realm_dictionary_resolve_in(h.dictionary(), realm(to), reinterpret_cast<realm_dictionary_t**>(&resolved));
        report(ok);
        Handle c{h.kind, to, h.type, h.embedded, own(resolved)};
        if (c.handle) {
            print(c);
            keep(std::move(c));
        }
        std::printf("\n");
    }

    void freeze()
    {
        std::printf("freeze\n");
        handles.erase(std::remove_if(handles.begin(), handles.end(), [](auto& h) { return h.realm == 2; }), handles.end());
        realms[2].reset(realm_freeze(realm(int(random.below(2)))));
        check(bool(realms[2]), "realm_freeze");
    }

    Ptr<realm_notification_token_t> add_callback(Handle& h, realm_key_path_array_t* paths)
    {
        auto number = new size_t(callbacks++);
        std::printf(" callback %zu for", *number);
        name(h);
        if (h.kind == Collection::list)
            return own(realm_list_add_notification_callback(h.list(), number, free_number, paths, on_collection));
        if (h.kind == Collection::set)
            return own(realm_set_add_notification_callback(h.set(), number, free_number, paths, on_collection));
        return own(realm_dictionary_add_notification_callback(h.dictionary(), number, free_number, paths, on_dictionary));
    }

    void observe()
    {
        auto& h = any();
        Ptr<realm_key_path_array_t> paths;
        std::printf("observe");
        if (h.type == RLM_PROPERTY_TYPE_OBJECT && !h.embedded && h.realm != 2 && random.one_in(3)) {
            const char* names[] = {"list_int", "mixed"};
            size_t n = random.below(3);
            std::printf(" %zu paths", n);
            paths = own(realm_create_key_path_array(realm(h.realm), cls, n, names));
            check(bool(paths), "realm_create_key_path_array");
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

    void change(Handle& h)
    {
        std::printf("  change");
        name(h);
        size_t size = 0, ndx = 0;
        bool found = false;
        // No collections, and no links to deleted objects.
        auto value = values.any_for(h.type);
        if (h.kind == Collection::list) {
            auto list = h.list();
            if (!realm_list_size(list, &size)) {
                print_error();
            }
            else if (size > 0 && random.one_in(3)) {
                size_t at = random.below(size);
                size_t to = random.below(size);
                if (random.one_in(2)) {
                    std::printf(" move %zu %zu", at, to);
                    report(realm_list_move(list, at, to));
                }
                else {
                    std::printf(" erase %zu", at);
                    report(realm_list_erase(list, at));
                }
            }
            else if (random.one_in(25)) {
                std::printf(" clear");
                report(realm_list_clear(list));
            }
            else if (h.embedded) {
                size_t at = random.below(size + 1);
                std::printf(" embedded %zu", at);
                report(bool(own(at < size && random.one_in(2) ? realm_list_set_embedded(list, at)
                                                              : realm_list_insert_embedded(list, at))));
            }
            else {
                size_t at = random.below(size + 1);
                std::printf(" value %zu ", at);
                print_value(value);
                report(at < size && random.one_in(2) ? realm_list_set(list, at, value) : realm_list_insert(list, at, value));
            }
        }
        else if (h.kind == Collection::set) {
            print_value(value);
            if (random.one_in(25))
                report(realm_set_clear(h.set()));
            else if (random.one_in(3))
                report(realm_set_erase(h.set(), value, &found));
            else
                report(realm_set_insert(h.set(), value, &ndx, &found));
            std::printf(" %zu %d", ndx, found);
        }
        else {
            // A key that is not possible makes the C++ code create an empty dictionary before it fails. It does not tell
            // the other handles, and then both free the same memory.
            std::string name = "k" + std::to_string(random.below(12));
            auto key = values.of(name);
            print_value(key);
            // When another handle cleared the dictionary, an insert frees the old memory again. A read forgets it.
            check(realm_dictionary_size(h.dictionary(), &size), "realm_dictionary_size");
            if (random.one_in(25)) {
                report(realm_dictionary_clear(h.dictionary()));
                // The C++ code does not tell the other handles that the memory is free. Another change does.
                create_object(h.realm);
            }
            else if (random.one_in(3)) {
                report(realm_dictionary_erase(h.dictionary(), key, &found));
            }
            else if (h.embedded) {
                report(bool(own(realm_dictionary_insert_embedded(h.dictionary(), key))));
            }
            else {
                std::printf("=");
                print_value(value);
                report(realm_dictionary_insert(h.dictionary(), key, value, &ndx, &found));
            }
            std::printf(" %zu %d", ndx, found);
        }
        std::printf("\n");
    }

    void write()
    {
        int writer = int(random.below(2));
        std::printf("write %d\n", writer);
        if (!realm_begin_write(realm(writer))) {
            // The notifiers of a dictionary fail when the dictionary of a new version is empty.
            print_error();
            std::printf(" in a write %d\n", realm_is_writable(realm(writer)));
            if (realm_is_writable(realm(writer)))
                check(realm_rollback(realm(writer)), "realm_rollback");
            return;
        }
        while (ids.size() < 5)
            create_object(writer);
        size_t changes = 1 + random.below(6);
        for (size_t i = 0; i < changes && !handles.empty(); ++i) {
            auto& h = any();
            if (h.realm == writer && valid(h))
                change(h);
        }
        if (random.one_in(12) && !handles.empty()) {
            // Not possible after a change.
            create_object(writer);
            auto& h = any();
            std::printf(" ");
            if (h.realm == writer)
                report(bool(add_callback(h, nullptr)));
            std::printf("\n");
        }
        if (deletes && random.one_in(6)) {
            size_t ndx = random.below(ids.size());
            if (auto obj = object(writer, ids[ndx])) {
                std::printf("  delete %" PRId64 "\n", ids[ndx]);
                check(realm_object_delete(obj.get()), "realm_object_delete");
            }
            ids.erase(ids.begin() + ndx);
            values.links.erase(values.links.begin() + ndx);
        }
        if (random.one_in(10)) {
            // The objects of this write are gone again.
            std::printf("  copy before the end of the write\n");
            if (!handles.empty())
                resolve();
        }
        check(realm_commit(realm(writer)), "realm_commit");
        refresh();
    }

    void run(size_t operations)
    {
        write();
        for (size_t i = 0; i < operations; ++i) {
            if (handles.size() < 6) {
                get();
                continue;
            }
            switch (random.below(16)) {
                case 0:
                case 1:
                case 2:
                    get();
                    break;
                case 3:
                    copy();
                    break;
                case 4:
                    compare();
                    break;
                case 5:
                case 6:
                    send();
                    break;
                case 7:
                    if (random.one_in(4))
                        send_other();
                    break;
                case 8:
                    resolve();
                    break;
                case 9:
                    if (random.one_in(6))
                        freeze();
                    break;
                case 10:
                case 11:
                    observe();
                    break;
                default:
                    write();
            }
        }
        tokens.clear();
        handles.clear();
    }
};

int run(uint64_t seed, size_t operations, const char* path)
{
    realm_delete_files(path, nullptr);
    auto props = make_properties();
    auto schema = make_schema(props);
    Driver driver(seed);
    for (int r : {0, 1}) {
        auto config = make_config(path, RLM_SCHEMA_MODE_AUTOMATIC);
        realm_config_set_schema(config.get(), schema.get());
        realm_config_set_schema_version(config.get(), 1);
        driver.realms[r].reset(realm_open(config.get()));
        check(bool(driver.realms[r]), "realm_open");
    }
    bool found = false;
    realm_class_info_t info{};
    check(realm_find_class(driver.realm(0), "C", &found, &info) && found, "realm_find_class");
    driver.cls = info.key;
    driver.props.resize(props.size());
    size_t n = 0;
    check(realm_get_class_properties(driver.realm(0), info.key, driver.props.data(), props.size(), &n) && n == props.size(),
          "realm_get_class_properties");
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
