// Random writes, and callbacks that print what changed, through the public C API.
//
// The callbacks are on objects, lists, sets, dictionaries and results (sorted, distinct, limited, and of collections),
// with and without key paths. Some transactions pass before the readers refresh, so that changes are merged. The
// objects link to each other, so that a change is found through links.
#include "probe.hpp"

namespace {

enum Target { OBJECT, LIST, SET, DICTIONARY, RESULTS };

struct Observer {
    int realm;
    /// Keeps the results of a callback in use.
    Ptr<realm_results_t> results;
    Ptr<realm_notification_token_t> token;
};

void print_indices(const char* name, const std::vector<size_t>& indices)
{
    if (indices.empty())
        return;
    std::printf(" %s", name);
    for (size_t ndx : indices)
        std::printf(" %zu", ndx);
}

void print_ranges(const char* name, const std::vector<realm_index_range_t>& ranges)
{
    if (ranges.empty())
        return;
    std::printf(" %s", name);
    for (auto& range : ranges)
        std::printf(" %zu-%zu", range.from, range.to);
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

// The user data of a callback is its number.
//
// Each callback also clones the changes, and reads the clone with too little room, and with nowhere to write to.

template <class T>
Ptr<T> clone(const T* handle)
{
    auto copy = own(static_cast<T*>(realm_clone(handle)));
    check(bool(copy), "realm_clone");
    return copy;
}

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
    auto copy = clone(changes);
    realm_property_key_t some[2] = {77, 77};
    // Which one it is depends on the order in a hash table.
    size_t one = realm_object_changes_get_modified_properties(copy.get(), some, 1);
    std::printf(" clone %d %zu %zu %zu\n", realm_object_changes_is_deleted(copy.get()),
                realm_object_changes_get_num_modified_properties(copy.get()),
                realm_object_changes_get_modified_properties(copy.get(), nullptr, 0), one);
    check(some[1] == 77, "too many properties");
}

void on_collection(realm_userdata_t number, const realm_collection_changes_t* changes)
{
    size_t del = 0, ins = 0, mod = 0, moves = 0, del_ranges = 0, ins_ranges = 0, mod_ranges = 0, range_moves = 0;
    bool cleared = false, deleted = false;
    realm_collection_changes_get_num_changes(changes, &del, &ins, &mod, &moves, &cleared, &deleted);
    realm_collection_changes_get_num_ranges(changes, &del_ranges, &ins_ranges, &mod_ranges, &range_moves);
    std::printf("    callback %zu: cleared %d deleted %d", *static_cast<size_t*>(number), cleared, deleted);
    // One more than there are: nothing is written there.
    std::vector<size_t> d(del + 1, 77), i(ins + 1, 77), m(mod + 1, 77), after(mod + 1, 77);
    std::vector<realm_collection_move_t> v(moves);
    realm_collection_changes_get_changes(changes, d.data(), d.size(), i.data(), i.size(), m.data(), m.size(), after.data(),
                                         after.size(), v.data(), moves);
    std::vector<realm_index_range_t> dr(del_ranges), ir(ins_ranges), mr(mod_ranges), ar(mod_ranges);
    realm_collection_changes_get_ranges(changes, dr.data(), del_ranges, ir.data(), ins_ranges, mr.data(), mod_ranges,
                                        ar.data(), mod_ranges, nullptr, 0);
    for (auto indices : {&d, &i, &m, &after}) {
        check(indices->back() == 77, "too many indices");
        indices->pop_back();
    }
    if (del + ins + mod > 24) {
        // The ranges say the same.
        std::printf(" %zu %zu %zu", del, ins, mod);
    }
    else {
        print_indices("del", d);
        print_indices("ins", i);
        print_indices("mod", m);
        print_indices("after", after);
    }
    print_ranges("del", dr);
    print_ranges("ins", ir);
    print_ranges("mod", mr);
    print_ranges("after", ar);
    std::printf(" moves %zu", range_moves);
    for (auto& move : v)
        std::printf(" %zu>%zu", move.from, move.to);
    auto copy = clone(changes);
    realm_collection_changes_get_num_changes(copy.get(), nullptr, nullptr, nullptr, nullptr, nullptr, nullptr);
    realm_collection_changes_get_num_ranges(copy.get(), nullptr, nullptr, nullptr, nullptr);
    realm_collection_changes_get_changes(copy.get(), nullptr, 0, nullptr, 0, nullptr, 0, nullptr, 0, nullptr, 0);
    realm_collection_changes_get_ranges(copy.get(), nullptr, 0, nullptr, 0, nullptr, 0, nullptr, 0, nullptr, 0);
    size_t some[4][2] = {{77, 77}, {77, 77}, {77, 77}, {77, 77}};
    realm_index_range_t some_ranges[4][2];
    for (auto& ranges : some_ranges)
        ranges[0] = ranges[1] = {77, 77};
    realm_collection_move_t some_moves[2] = {{77, 77}, {77, 77}};
    realm_collection_changes_get_changes(copy.get(), some[0], 1, some[1], 1, some[2], 1, some[3], 1, some_moves, 1);
    realm_collection_changes_get_ranges(copy.get(), some_ranges[0], 1, some_ranges[1], 1, some_ranges[2], 1, some_ranges[3], 1,
                                        some_moves, 1);
    std::printf(" clone");
    for (int i = 0; i < 4; ++i) {
        std::printf(" %zu %zu-%zu", some[i][0], some_ranges[i][0].from, some_ranges[i][0].to);
        check(some[i][1] == 77 && some_ranges[i][1].from == 77, "too many changes");
    }
    std::printf(" %zu>%zu\n", some_moves[0].from, some_moves[0].to);
    check(some_moves[1].from == 77, "too many moves");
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
    auto copy = clone(changes);
    realm_dictionary_get_changes(copy.get(), nullptr, nullptr, nullptr, nullptr);
    size_t unused = 5;
    realm_dictionary_get_changed_keys(copy.get(), nullptr, &unused, nullptr, &unused, nullptr, nullptr, nullptr);
    std::printf(" clone %zu", unused);
    for (size_t room : {0, 1}) {
        realm_value_t some[3][1];
        size_t n[3] = {room, room, room};
        realm_dictionary_get_changed_keys(copy.get(), some[0], &n[0], some[1], &n[1], some[2], &n[2], &cleared);
        std::printf(" room %zu:", room);
        for (int i = 0; i < 3; ++i) {
            std::printf(" %zu ", n[i]);
            // Without enough room for all of them, it writes none.
            if (n[i] == 1 && room == 1)
                print_value(some[i][0]);
        }
    }
    std::printf("\n");
}

void free_number(realm_userdata_t number)
{
    std::printf("    freed %zu\n", *static_cast<size_t*>(number));
    delete static_cast<size_t*>(number);
}

enum Prop { ID, N, S, LINK, LIST_INT, LIST_LINK, SET_INT, SET_LINK, DICT_INT, DICT_LINK, LIST_EMBEDDED, BACKLINKS, PROPS };

Ptr<realm_schema_t> make_link_schema()
{
    auto property = [](const char* name, realm_property_type_e type, realm_collection_type_e collection, int flags = 0,
                       const char* target = "", const char* origin = "") {
        return realm_property_info_t{name, "", type, collection, target, origin, 0, flags};
    };
    constexpr auto NONE = RLM_COLLECTION_TYPE_NONE, LIST = RLM_COLLECTION_TYPE_LIST, SET = RLM_COLLECTION_TYPE_SET,
                   DICT = RLM_COLLECTION_TYPE_DICTIONARY;
    constexpr auto INT = RLM_PROPERTY_TYPE_INT, LINKS = RLM_PROPERTY_TYPE_OBJECT;
    constexpr int null = RLM_PROPERTY_NULLABLE;
    const realm_property_info_t object[PROPS] = {
        property("_id", INT, NONE, RLM_PROPERTY_PRIMARY_KEY),
        property("n", INT, NONE),
        property("s", RLM_PROPERTY_TYPE_STRING, NONE, null),
        property("link", LINKS, NONE, null, "T"),
        property("list_int", INT, LIST),
        property("list_link", LINKS, LIST, 0, "T"),
        property("set_int", INT, SET),
        property("set_link", LINKS, SET, 0, "T"),
        property("dict_int", INT, DICT),
        property("dict_link", LINKS, DICT, null, "T"),
        property("list_embedded", LINKS, LIST, 0, "E"),
        property("backs", RLM_PROPERTY_TYPE_LINKING_OBJECTS, LIST, 0, "T", "link"),
    };
    const realm_property_info_t embedded[] = {property("n", INT, NONE), property("link", LINKS, NONE, null, "T")};
    const realm_class_info_t classes[] = {{"T", "_id", PROPS - 1, 1, 0, RLM_CLASS_NORMAL},
                                          {"E", "", 2, 0, 0, RLM_CLASS_EMBEDDED}};
    const realm_property_info_t* lists[] = {object, embedded};
    auto schema = own(realm_schema_new(classes, 2, lists));
    check(bool(schema), "realm_schema_new");
    return schema;
}

struct Driver {
    Random random;
    Values values{random};
    Ptr<realm_t> realms[2];
    realm_class_key_t cls = 0;
    realm_class_key_t embedded_cls = 0;
    realm_property_key_t keys[PROPS]{};
    realm_property_key_t embedded_n = 0, embedded_link = 0;
    std::vector<int64_t> ids;
    int64_t next_id = 0;
    std::deque<Observer> observers;
    size_t callbacks = 0;
    /// Small runs have more changes to the same objects.
    size_t max_objects = random.one_in(3) ? 6 : random.one_in(3) ? 300 : 40;
    size_t max_elements = random.one_in(3) ? 4 : 60;
    /// An object of each realm that was found some time ago.
    Ptr<realm_object_t> kept[2];
    /// The notifiers follow the links four levels deep, so many links would take minutes.
    static constexpr size_t max_links = 5;
    /// If objects are deleted in this run. The notifier of results of plain values reads a null list when the object is
    /// deleted before its first run, so without them.
    bool deletes = !random.one_in(4);

    explicit Driver(uint64_t seed)
        : random{seed}
    {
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

    /// One of the objects that callbacks and changes meet at.
    int64_t some_id()
    {
        return ids[random.below(random.one_in(3) ? ids.size() : std::min<size_t>(ids.size(), 4))];
    }

    Ptr<realm_object_t> object(int r, int64_t id)
    {
        bool found = false;
        auto obj = own(realm_object_find_with_primary_key(realm(r), cls, values.of(id), &found));
        if (!found)
            realm_clear_last_error();
        return obj;
    }

    realm_value_t link(int r)
    {
        auto obj = object(r, some_id());
        check(bool(obj), "link");
        realm_value_t v{};
        v.type = RLM_TYPE_LINK;
        v.link = realm_object_as_link(obj.get());
        return v;
    }

    realm_value_t key()
    {
        static const std::string names[] = {"a", "b", "c", "d", "e", "key", "Key", "a longer key that is not in place", "",
                                            "\xc3\xa9"};
        return values.of(names[random.below(std::size(names))]);
    }

    // ---- Callbacks ----

    Ptr<realm_key_path_array_t> key_paths(int r)
    {
        static const char* const names[] = {"n",           "s",           "link",         "link.n",        "link.link.n",
                                            "list_link.n", "list_link",   "list_int",     "set_link.s",    "dict_link.n",
                                            "dict_int",    "backs",       "backs.n",      "backs.link.s",  "*",
                                            "*.*",         "link.*",      "list_link.*.n", "*.*.*.*.*",     "list_embedded.n",
                                            "list_embedded.link.n",       "nothing",      "n.n",           "link.link.link.link.link.n"};
        size_t n = random.below(4);
        std::vector<const char*> paths;
        for (size_t i = 0; i < n; ++i) {
            paths.push_back(names[random.below(std::size(names))]);
            std::printf(" %s", paths.back());
        }
        auto result = own(realm_create_key_path_array(realm(r), cls, n, paths.data()));
        if (!result) {
            print_error();
            return result;
        }
        if (random.one_in(8)) {
            check(!realm_clone(result.get()), "clone of key paths");
            print_error();
            auto none = own(realm_create_key_path_array(realm(r), cls, 3, nullptr));
            check(bool(none), "realm_create_key_path_array");
            std::printf(" equals %d %d frozen %d", realm_equals(none.get(), none.get()), realm_equals(none.get(), result.get()),
                        realm_is_frozen(none.get()));
            if (random.one_in(2))
                return none;
        }
        return result;
    }

    Ptr<realm_results_t> make_results(int r, realm_object_t* obj)
    {
        Ptr<realm_results_t> results;
        if (random.one_in(3)) {
            switch (random.below(deletes ? 3 : 4)) {
                case 0:
                    std::printf(" list_link");
                    results = own(realm_list_to_results(own(realm_get_list(obj, keys[LIST_LINK])).get()));
                    break;
                case 1:
                    std::printf(" set_link");
                    results = own(realm_set_to_results(own(realm_get_set(obj, keys[SET_LINK])).get()));
                    break;
                case 2:
                    std::printf(" backlinks");
                    results = own(realm_get_backlinks(obj, cls, keys[random.one_in(2) ? LINK : LIST_LINK]));
                    break;
                default:
                    std::printf(" list_int");
                    results = own(realm_list_to_results(own(realm_get_list(obj, keys[LIST_INT])).get()));
                    return results;
            }
        }
        else {
            static const char* const queries[] = {
                "TRUEPREDICATE", "n > 1", "s == nil", "link.n > 1", "list_link.@count > 2", "ANY list_link.n == 3",
                "ANY list_int == 1", "n > 0 SORT(n ASC)", "n >= 0 SORT(s DESC, _id ASC)", "TRUEPREDICATE SORT(link.n ASC)",
                "TRUEPREDICATE DISTINCT(n)", "TRUEPREDICATE SORT(n DESC) DISTINCT(s) LIMIT(5)", "TRUEPREDICATE LIMIT(3)",
                "TRUEPREDICATE SORT(n ASC) LIMIT(7)", "@links.@count > 1", "link.link.n == 1"};
            auto text = queries[random.below(std::size(queries))];
            std::printf(" \"%s\"", text);
            auto query = own(realm_query_parse(realm(r), cls, text, 0, nullptr));
            check(bool(query), "realm_query_parse");
            results = random.one_in(8) ? own(realm_object_find_all(realm(r), cls)) : own(realm_query_find_all(query.get()));
        }
        check(bool(results), "results");
        if (random.one_in(5)) {
            std::printf(" sorted");
            results = own(realm_results_sort(results.get(), random.one_in(2) ? "n ASC, _id ASC" : "link.s DESC"));
        }
        if (random.one_in(8)) {
            std::printf(" distinct");
            results = own(realm_results_distinct(results.get(), "n"));
        }
        if (random.one_in(8)) {
            std::printf(" limited");
            results = own(realm_results_limit(results.get(), random.below(6)));
        }
        check(bool(results), "results of results");
        if (random.one_in(4)) {
            size_t count = 0;
            check(realm_results_count(results.get(), &count), "realm_results_count");
            std::printf(" count %zu", count);
        }
        return results;
    }

    /// Adds a callback to an object that was maybe deleted after it was found.
    void observe_kept(int r)
    {
        if (!kept[r])
            return;
        auto number = new size_t(callbacks++);
        std::printf(" kept %zu", *number);
        auto token = own(realm_object_add_notification_callback(kept[r].get(), number, free_number, nullptr, on_object));
        report(bool(token));
        if (token)
            observers.push_back(Observer{r, nullptr, std::move(token)});
    }

    void observe(int r)
    {
        std::printf("  observe %zu@%d", callbacks, r);
        auto obj = object(r, some_id());
        if (!obj) {
            // Not yet or not any more in this version.
            std::printf(" no object\n");
            return;
        }
        if (random.one_in(12))
            observe_kept(r);
        if (random.one_in(4))
            kept[r] = object(r, some_id());
        Observer observer{r, nullptr, nullptr};
        auto target = Target(random.below(RESULTS + 3));
        bool links = random.one_in(2);
        Ptr<realm_key_path_array_t> paths;
        if (random.one_in(2) && (target == OBJECT || target >= RESULTS || links)) {
            paths = key_paths(r);
            if (!paths) {
                std::printf("\n");
                return;
            }
        }
        auto number = new size_t(callbacks++);
        std::printf(" object %" PRId64, realm_object_get_key(obj.get()));
        switch (target) {
            case OBJECT:
                observer.token = own(realm_object_add_notification_callback(obj.get(), number, free_number, paths.get(), on_object));
                break;
            case LIST: {
                bool embedded = links && !paths && random.one_in(3);
                std::printf(" list %d %d", links, embedded);
                auto list = own(realm_get_list(obj.get(), keys[embedded ? LIST_EMBEDDED : links ? LIST_LINK : LIST_INT]));
                observer.token = own(realm_list_add_notification_callback(list.get(), number, free_number, paths.get(), on_collection));
                break;
            }
            case SET: {
                std::printf(" set %d", links);
                auto set = own(realm_get_set(obj.get(), keys[links ? SET_LINK : SET_INT]));
                observer.token = own(realm_set_add_notification_callback(set.get(), number, free_number, paths.get(), on_collection));
                break;
            }
            case DICTIONARY: {
                std::printf(" dictionary %d", links);
                auto dict = own(realm_get_dictionary(obj.get(), keys[links ? DICT_LINK : DICT_INT]));
                observer.token =
                    own(realm_dictionary_add_notification_callback(dict.get(), number, free_number, paths.get(), on_dictionary));
                break;
            }
            default:
                std::printf(" results");
                observer.results = make_results(r, obj.get());
                observer.token = own(realm_results_add_notification_callback(observer.results.get(), number, free_number,
                                                                             paths.get(), on_collection));
        }
        report(bool(observer.token));
        std::printf("\n");
        if (observer.token)
            observers.push_back(std::move(observer));
    }

    void drop()
    {
        if (observers.empty())
            return;
        size_t ndx = random.below(observers.size());
        std::printf("  drop\n");
        // Without the token but with the results, or both.
        observers.erase(observers.begin() + ndx);
    }

    void refresh(int r)
    {
        std::printf("  refresh %d\n", r);
        bool refreshed = false;
        report(realm_refresh(realm(r), &refreshed));
        std::printf(" %d\n", refreshed);
    }

    // ---- Changes ----

    void create(int r)
    {
        int64_t id = next_id++;
        auto obj = own(realm_object_create_with_primary_key(realm(r), cls, values.of(id)));
        check(bool(obj), "realm_object_create_with_primary_key");
        ids.push_back(id);
        std::printf("    create %" PRId64 "\n", id);
        set_scalar(r, obj.get(), N);
        if (random.one_in(2))
            set_scalar(r, obj.get(), S);
        if (random.one_in(2))
            set_scalar(r, obj.get(), LINK);
    }

    void set_scalar(int r, realm_object_t* obj, Prop prop)
    {
        auto v = prop == N      ? values.of(int64_t(random.below(5)))
                 : prop == S    ? (random.one_in(3) ? values.null() : values.of(values.strings[random.below(16)]))
                 : random.one_in(4) ? values.null()
                                    : link(r);
        std::printf("    set %d ", prop);
        print_value(v);
        report(realm_set_value(obj, keys[prop], v, false));
        std::printf("\n");
    }

    void change_list(int r, realm_object_t* obj, bool links)
    {
        auto list = own(realm_get_list(obj, keys[links ? LIST_LINK : LIST_INT]));
        check(bool(list), "realm_get_list");
        auto value = [&] {
            return links ? link(r) : values.of(int64_t(random.below(6)));
        };
        for (size_t i = 0, n = 1 + random.below(random.one_in(4) ? 30 : 4); i < n; ++i) {
            size_t size = 0;
            check(realm_list_size(list.get(), &size), "realm_list_size");
            size_t op = random.below(12);
            size_t ndx = size ? random.below(size) : 0;
            if (size == 0 || (op < 6 && size < (links ? max_links : max_elements))) {
                ndx = random.one_in(2) ? size : ndx;
                std::printf("    insert %zu", ndx);
                report(realm_list_insert(list.get(), ndx, value()));
            }
            else if (op < 8) {
                std::printf("    set %zu", ndx);
                report(realm_list_set(list.get(), ndx, value()));
            }
            else if (op < 10) {
                std::printf("    erase %zu", ndx);
                report(realm_list_erase(list.get(), ndx));
            }
            else if (op == 10 || !random.one_in(6)) {
                size_t to = random.below(size);
                std::printf("    move %zu %zu", ndx, to);
                report(realm_list_move(list.get(), ndx, to));
            }
            else {
                std::printf("    clear");
                report(realm_list_clear(list.get()));
            }
            std::printf("\n");
        }
    }

    void change_set(int r, realm_object_t* obj, bool links)
    {
        auto set = own(realm_get_set(obj, keys[links ? SET_LINK : SET_INT]));
        check(bool(set), "realm_get_set");
        for (size_t i = 0, n = 1 + random.below(5); i < n; ++i) {
            auto v = links ? link(r) : values.of(int64_t(random.below(12)));
            size_t ndx = 0;
            bool changed = false;
            size_t op = random.below(20);
            size_t size = 0;
            check(realm_set_size(set.get(), &size), "realm_set_size");
            if (links && op < 12 && size >= max_links)
                op = 12;
            std::printf("    set %s ", op < 12 ? "insert" : op < 19 ? "erase" : "clear");
            print_value(v);
            report(op < 12   ? realm_set_insert(set.get(), v, &ndx, &changed)
                   : op < 19 ? realm_set_erase(set.get(), v, &changed)
                             : realm_set_clear(set.get()));
            std::printf(" %zu %d\n", ndx, changed);
        }
    }

    void change_dictionary(int r, realm_object_t* obj, bool links)
    {
        auto dict = own(realm_get_dictionary(obj, keys[links ? DICT_LINK : DICT_INT]));
        check(bool(dict), "realm_get_dictionary");
        for (size_t i = 0, n = 1 + random.below(5); i < n; ++i) {
            auto k = key();
            auto v = !links ? values.of(int64_t(random.below(5))) : random.one_in(6) ? values.null() : link(r);
            size_t ndx = 0;
            bool changed = false;
            size_t op = random.below(20);
            size_t size = 0;
            check(realm_dictionary_size(dict.get(), &size), "realm_dictionary_size");
            if (links && op < 13 && size >= max_links)
                op = 13;
            std::printf("    dictionary %s ", op < 13 ? "insert" : op < 19 ? "erase" : "clear");
            print_value(k);
            if (op == 19) {
                report(realm_dictionary_clear(dict.get()));
                // See `handles_probe`: another change after a clear.
                report(realm_dictionary_insert(dict.get(), k, v, &ndx, &changed));
            }
            else {
                report(op < 13 ? realm_dictionary_insert(dict.get(), k, v, &ndx, &changed)
                               : realm_dictionary_erase(dict.get(), k, &changed));
            }
            std::printf(" %d\n", changed);
        }
    }

    void change_embedded(int r, realm_object_t* obj)
    {
        auto list = own(realm_get_list(obj, keys[LIST_EMBEDDED]));
        check(bool(list), "realm_get_list");
        size_t size = 0;
        check(realm_list_size(list.get(), &size), "realm_list_size");
        size_t op = random.below(5);
        size_t ndx = size ? random.below(size) : 0;
        if (size && op == 0) {
            std::printf("    embedded erase %zu", ndx);
            report(realm_list_erase(list.get(), ndx));
        }
        else if (size && op == 1) {
            size_t to = random.below(size);
            std::printf("    embedded move %zu %zu", ndx, to);
            report(realm_list_move(list.get(), ndx, to));
        }
        else {
            bool insert = size == 0 || (op == 2 && size < 6);
            std::printf("    embedded %s %zu", insert ? "insert" : "change", ndx);
            auto inner = own(insert ? realm_list_insert_embedded(list.get(), ndx) : realm_list_get_linked_object(list.get(), ndx));
            check(bool(inner), "embedded object");
            report(realm_set_value(inner.get(), embedded_n, values.of(int64_t(random.below(5))), false));
            if (random.one_in(2))
                report(realm_set_value(inner.get(), embedded_link, link(r), false));
        }
        std::printf("\n");
    }

    void change(int r)
    {
        size_t op = random.below(24);
        if (ids.size() < 4 || (op < 4 && ids.size() < max_objects)) {
            create(r);
            return;
        }
        if ((op == 4 || op == 5) && !deletes)
            return;
        if (op == 4) {
            size_t ndx = random.below(ids.size());
            std::printf("    delete %" PRId64 "\n", ids[ndx]);
            check(realm_object_delete(object(r, ids[ndx]).get()), "realm_object_delete");
            ids.erase(ids.begin() + ndx);
            return;
        }
        if (op == 5) {
            if (!random.one_in(4))
                return;
            auto query = own(realm_query_parse(realm(r), cls, "n == 2", 0, nullptr));
            auto results = own(realm_query_find_all(query.get()));
            std::printf("    delete all with n == 2");
            report(realm_results_delete_all(results.get()));
            std::printf("\n");
            ids.erase(std::remove_if(ids.begin(), ids.end(), [&](int64_t id) { return !object(r, id); }), ids.end());
            return;
        }
        int64_t id = some_id();
        auto obj = object(r, id);
        check(bool(obj), "object");
        std::printf("    object %" PRId64 "\n", id);
        switch (op) {
            case 6:
            case 7:
            case 8:
                return set_scalar(r, obj.get(), N);
            case 9:
                return set_scalar(r, obj.get(), S);
            case 10:
            case 11:
                return set_scalar(r, obj.get(), LINK);
            case 12:
            case 13:
            case 14:
                return change_list(r, obj.get(), true);
            case 15:
            case 16:
                return change_list(r, obj.get(), false);
            case 17:
                return change_set(r, obj.get(), true);
            case 18:
                return change_set(r, obj.get(), false);
            case 19:
                return change_dictionary(r, obj.get(), true);
            case 20:
                return change_dictionary(r, obj.get(), false);
            default:
                return change_embedded(r, obj.get());
        }
    }

    void write()
    {
        int r = int(random.below(2));
        std::printf("write %d\n", r);
        if (!realm_begin_write(realm(r))) {
            print_error();
            std::printf(" in a write %d\n", realm_is_writable(realm(r)));
            if (realm_is_writable(realm(r)))
                check(realm_rollback(realm(r)), "realm_rollback");
            return;
        }
        std::printf("  changes\n");
        bool cancel = random.one_in(12) && !ids.empty();
        auto old_ids = ids;
        for (size_t i = 0, n = 1 + random.below(random.one_in(4) ? 25 : 5); i < n || ids.empty(); ++i)
            change(r);
        std::printf("  %s\n", cancel ? "rollback" : "commit");
        if (cancel) {
            check(realm_rollback(realm(r)), "realm_rollback");
            ids = old_ids;
        }
        else {
            check(realm_commit(realm(r)), "realm_commit");
        }
    }

    /// At most this many: the links between the objects become more, and following them takes minutes later.
    static constexpr size_t max_operations = 250;

    void run(size_t operations)
    {
        operations = std::min(operations, max_operations);
        write();
        for (size_t i = 0; i < operations; ++i) {
            size_t op = random.below(12);
            if (observers.size() < 5 || (op == 0 && observers.size() < 16))
                observe(int(random.below(2)));
            else if (op == 1)
                drop();
            else if (op < 5)
                refresh(int(random.below(2)));
            else
                write();
        }
        refresh(0);
        refresh(1);
        observers.clear();
        for (auto& obj : kept)
            obj.reset();
    }
};

int run(uint64_t seed, size_t operations, const char* path)
{
    realm_delete_files(path, nullptr);
    auto schema = make_link_schema();
    Driver driver(seed);
    for (auto& realm : driver.realms) {
        auto config = make_config(path, RLM_SCHEMA_MODE_AUTOMATIC);
        realm_config_set_schema(config.get(), schema.get());
        realm_config_set_schema_version(config.get(), 1);
        realm.reset(realm_open(config.get()));
        check(bool(realm), "realm_open");
    }
    auto find = [&](const char* name, realm_class_key_t& key, auto... keys) {
        bool found = false;
        realm_class_info_t info{};
        check(realm_find_class(driver.realm(0), name, &found, &info) && found, "realm_find_class");
        key = info.key;
        (
            [&](std::pair<const char*, realm_property_key_t*> prop) {
                realm_property_info_t p{};
                check(realm_find_property(driver.realm(0), key, prop.first, &found, &p) && found, prop.first);
                *prop.second = p.key;
            }(keys),
            ...);
    };
    using P = std::pair<const char*, realm_property_key_t*>;
    auto k = driver.keys;
    find("T", driver.cls, P{"_id", k + ID}, P{"n", k + N}, P{"s", k + S}, P{"link", k + LINK}, P{"list_int", k + LIST_INT},
         P{"list_link", k + LIST_LINK}, P{"set_int", k + SET_INT}, P{"set_link", k + SET_LINK}, P{"dict_int", k + DICT_INT},
         P{"dict_link", k + DICT_LINK}, P{"list_embedded", k + LIST_EMBEDDED});
    find("E", driver.embedded_cls, P{"n", &driver.embedded_n}, P{"link", &driver.embedded_link});
    driver.run(operations);
    dump(driver.realm(0));
    for (auto& realm : driver.realms)
        check(realm_close(realm.get()), "realm_close");
    return 0;
}

} // namespace

int main(int argc, char** argv)
{
    return probe_main(argc, argv, run);
}
