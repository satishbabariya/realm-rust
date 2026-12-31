// Drives lists, sets and dictionaries through the public C API only.
//
//   collections_probe run <seed> <operations> <new.realm>   random operations, prints the outcome of each
//   collections_probe dump <file.realm>                     prints the whole content of a file
//
// Built twice, against the oracle and against the hybrid. For one seed both must print the same and write
// the same file, and each must read the file of the other. Nothing here knows how an object is laid out in
// memory or when memory is allocated, so this stays valid when a class gets an ordinary Rust type.

#include "probe.hpp"

namespace {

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
        // If the first insertion into a nested list fails, C++ does not tell the list around it that it has a new root, and that
        // damages the file. `failed_first_insertion` in the tests of the crate `realm` has this case.
        size_t ndx = depth > 0 && size == 0 ? 0 : index(size);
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
    return probe_main(argc, argv, run);
}
