// Random schemas, and what is done with realms as a whole, through the public C API.
//
// Up to three realms of one file are open. They are opened in all schema modes, with schemas that change a little each
// time, and with functions for migrations, for the first data and for compaction. Between that there are writes (also
// asynchronous ones), schema updates, refreshes, frozen copies, compactions, conversions and callbacks.
#include "probe.hpp"

#include <chrono>
#include <condition_variable>
#include <mutex>
#include <thread>

namespace {

// ---- The scheduler ----

/// Work comes from other threads, and is done when the probe asks for it.
struct Queue {
    std::mutex mutex;
    std::condition_variable changed;
    std::deque<realm_work_queue_t*> work;

    void push(realm_work_queue_t* queue)
    {
        std::lock_guard lock(mutex);
        work.push_back(queue);
        changed.notify_all();
    }

    /// Does the next work. Returns false if none comes for some time.
    bool perform()
    {
        realm_work_queue_t* queue;
        {
            std::unique_lock lock(mutex);
            if (!changed.wait_for(lock, std::chrono::seconds(20), [&] { return !work.empty(); }))
                return false;
            queue = work.front();
            work.pop_front();
        }
        realm_scheduler_perform_work(queue);
        return true;
    }

    void perform_all()
    {
        while (!empty())
            perform();
    }

    bool empty()
    {
        std::lock_guard lock(mutex);
        return work.empty();
    }
};

// ---- Schemas ----

struct Prop {
    std::string name;
    realm_property_type_e type;
    realm_collection_type_e collection = RLM_COLLECTION_TYPE_NONE;
    int flags = 0;
    std::string target = "";
    std::string origin = "";
    std::string public_name = "";
};

struct Class {
    std::string name;
    int flags = RLM_CLASS_NORMAL;
    std::vector<Prop> props;
};

using Classes = std::vector<Class>;

Ptr<realm_schema_t> make_random_schema(const Classes& classes)
{
    std::vector<realm_class_info_t> infos;
    std::deque<std::vector<realm_property_info_t>> props;
    std::vector<const realm_property_info_t*> lists;
    for (auto& cls : classes) {
        auto& list = props.emplace_back();
        const char* primary_key = "";
        size_t computed = 0;
        for (auto& p : cls.props) {
            if (p.flags & RLM_PROPERTY_PRIMARY_KEY)
                primary_key = p.name.c_str();
            computed += p.type == RLM_PROPERTY_TYPE_LINKING_OBJECTS;
            list.push_back({p.name.c_str(), p.public_name.c_str(), p.type, p.collection, p.target.c_str(), p.origin.c_str(), 0,
                            p.flags});
        }
        // The computed ones are last.
        std::stable_partition(list.begin(), list.end(), [](auto& p) { return p.type != RLM_PROPERTY_TYPE_LINKING_OBJECTS; });
        infos.push_back({cls.name.c_str(), primary_key, list.size() - computed, computed, 0, cls.flags});
        lists.push_back(list.data());
    }
    return own(realm_schema_new(infos.data(), infos.size(), lists.data()));
}

struct Driver;

/// The user data of a function. It says when it is freed.
struct UserData {
    Driver* driver;
    size_t number;
    /// The callback only says that the write has begun. The write is done after it.
    bool notify_only = false;
};

void free_user_data(realm_userdata_t p)
{
    std::printf("    freed %zu\n", static_cast<UserData*>(p)->number);
}

struct Driver {
    Random random;
    std::string path;
    Values values{random};
    Queue queue;
    Ptr<realm_scheduler_t> scheduler;
    Ptr<realm_t> realms[3];
    /// The mode that each was opened with.
    realm_schema_mode_e realm_modes[3] = {};
    Classes realm_classes[3];
    uint64_t realm_versions[3] = {};
    Classes classes;
    /// `realm_update_schema` sets version 0, so that is the only version in some runs.
    bool versioned = !random.one_in(4);
    uint64_t version = versioned;
    std::vector<UserData> user_datas = std::vector<UserData>(100000);
    size_t functions = 0;
    /// The user data of the functions in a config is freed with the config, but the realm uses it later.
    std::vector<Ptr<realm_config_t>> configs;
    /// Asynchronous writes that have not called back yet.
    int pending = 0;
    /// If a write was begun by an asynchronous write that is `notify_only`.
    bool open_write = false;
    /// If the file was compacted or reset since all realms were closed. C++ then opens it again, but not what it needs for
    /// asynchronous writes.
    bool reopened = false;
    /// If another one waits. A synchronous commit would let another thread ask for its lock, while it is about to run.
    bool more_writes = false;
    /// The realm that has an asynchronous write.
    realm_t* async_realm = nullptr;
    std::vector<std::pair<int, Ptr<realm_callback_token_t>>> tokens;
    std::vector<std::pair<int, Ptr<realm_refresh_callback_token_t>>> refresh_tokens;

    Driver(uint64_t seed, const char* path)
        : random{seed}
        , path(path)
    {
        scheduler = own(realm_scheduler_new(
            &queue, nullptr,
            [](realm_userdata_t queue, realm_work_queue_t* work) { static_cast<Queue*>(queue)->push(work); },
            [](realm_userdata_t) { return true; }, [](const realm_userdata_t, const realm_userdata_t) { return true; },
            [](realm_userdata_t) { return true; }));
        for (size_t i = 0, n = 2 + random.below(3); i < n; ++i) {
            auto before = classes;
            add_class();
            if (!is_valid())
                classes = before;
        }
    }

    /// The next user data. A config frees what it has in the order of the addresses.
    UserData* user_data()
    {
        check(functions < user_datas.size(), "too many functions");
        auto& data = user_datas[functions];
        data = {this, functions++, false};
        return &data;
    }

    /// Prints a text without the path of the file, which is another one in each stack.
    void print_text(std::string text)
    {
        for (size_t at; (at = text.find(path)) != std::string::npos;)
            text.replace(at, path.size(), "PATH");
        std::printf("%s", text.c_str());
    }

    bool report(bool ok)
    {
        realm_error_t err;
        if (ok) {
            std::printf(" ok");
        }
        else if (realm_get_last_error(&err)) {
            std::printf(" error %d/%u \"", int(err.error), unsigned(err.categories));
            print_text(err.message);
            std::printf("\"");
            if (err.user_code_error)
                std::printf(" of function %zu", static_cast<UserData*>(err.user_code_error)->number);
            realm_clear_last_error();
        }
        else {
            std::printf(" failed without an error");
        }
        return ok;
    }

    // ---- Random schemas ----

    std::string class_name()
    {
        static const char* const names[] = {"A", "B", "C", "D", "Longer name of a class"};
        return names[random.below(std::size(names))];
    }

    std::string prop_name()
    {
        static const char* const names[] = {"a", "b", "c", "d", "e", "f", "a longer name, not in place"};
        return names[random.below(std::size(names))];
    }

    /// Without asynchronous writes, which cannot go on after a commit that is over the limit, and with one schema: when it
    /// is over the limit and the schema cannot be changed, C++ stops the process.
    bool limit_versions = random.one_in(4);

    bool valid_props = !random.one_in(6);

    Prop make_prop()
    {
        Prop p{prop_name(), KINDS[random.below(std::size(KINDS))].type};
        if (random.one_in(3))
            p.collection = realm_collection_type_e(1 + random.below(3));
        if (random.one_in(3))
            p.flags |= RLM_PROPERTY_NULLABLE;
        if (random.one_in(6))
            p.public_name = "public " + p.name;
        bool is_link = p.type == RLM_PROPERTY_TYPE_OBJECT;
        if (is_link)
            p.target = classes.empty() || random.one_in(12) ? class_name() : classes[random.below(classes.size())].name;
        if (random.one_in(8))
            p.flags |= RLM_PROPERTY_INDEXED;
        if (valid_props || !random.one_in(6)) {
            // What the schema needs to be valid.
            if (p.type == RLM_PROPERTY_TYPE_MIXED)
                p.flags |= RLM_PROPERTY_NULLABLE;
            if (is_link) {
                bool nullable = p.collection == RLM_COLLECTION_TYPE_NONE || p.collection == RLM_COLLECTION_TYPE_DICTIONARY;
                p.flags = nullable ? RLM_PROPERTY_NULLABLE : 0;
            }
            if (p.collection || p.type == RLM_PROPERTY_TYPE_FLOAT || p.type == RLM_PROPERTY_TYPE_DOUBLE ||
                p.type == RLM_PROPERTY_TYPE_BINARY || p.type == RLM_PROPERTY_TYPE_DECIMAL128)
                p.flags &= ~RLM_PROPERTY_INDEXED;
        }
        else if (random.one_in(3)) {
            p.type = RLM_PROPERTY_TYPE_LINKING_OBJECTS;
            p.collection = random.one_in(3) ? RLM_COLLECTION_TYPE_NONE : RLM_COLLECTION_TYPE_LIST;
            p.flags = 0;
            p.target = class_name();
            p.origin = prop_name();
        }
        return p;
    }

    void add_class()
    {
        Class cls{class_name(), RLM_CLASS_NORMAL, {}};
        bool exists = std::any_of(classes.begin(), classes.end(), [&](auto& c) { return c.name == cls.name; });
        if (exists && valid_props)
            return;
        if (random.one_in(2)) {
            static const realm_property_type_e types[] = {RLM_PROPERTY_TYPE_INT, RLM_PROPERTY_TYPE_STRING,
                                                          RLM_PROPERTY_TYPE_UUID, RLM_PROPERTY_TYPE_OBJECT_ID};
            int nullable = random.one_in(3) ? RLM_PROPERTY_NULLABLE : 0;
            cls.props.push_back({"_id", types[random.below(4)], RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_PRIMARY_KEY | nullable});
        }
        else if (random.one_in(3)) {
            cls.flags = random.one_in(8) ? RLM_CLASS_ASYMMETRIC : RLM_CLASS_EMBEDDED;
        }
        classes.push_back(cls);
        for (size_t i = 0, n = 1 + random.below(4); i < n; ++i)
            add_prop(classes.back());
    }

    void add_prop(Class& cls)
    {
        auto p = make_prop();
        bool exists = std::any_of(cls.props.begin(), cls.props.end(), [&](auto& other) { return other.name == p.name; });
        if (!exists || !valid_props)
            cls.props.push_back(p);
        // The other side of a link.
        if (p.type == RLM_PROPERTY_TYPE_OBJECT && random.one_in(4)) {
            for (auto& target : classes) {
                std::string name = "links_" + cls.name + "_" + p.name;
                bool has = std::any_of(target.props.begin(), target.props.end(), [&](auto& other) { return other.name == name; });
                if (target.name == p.target && !has && target.flags == RLM_CLASS_NORMAL) {
                    target.props.push_back({name, RLM_PROPERTY_TYPE_LINKING_OBJECTS, RLM_COLLECTION_TYPE_LIST, 0, cls.name, p.name});
                    break;
                }
            }
        }
    }

    void change_schema()
    {
        if (classes.empty() || random.one_in(6)) {
            add_class();
            return;
        }
        size_t ndx = random.below(classes.size());
        auto& cls = classes[ndx];
        switch (random.below(9)) {
            case 0:
                classes.erase(classes.begin() + ndx);
                break;
            case 1:
            case 2:
            case 3:
                add_prop(cls);
                break;
            case 4:
            case 5:
                if (cls.props.size() > 1)
                    cls.props.erase(cls.props.begin() + random.below(cls.props.size()));
                break;
            case 6: {
                // Another type with the same name.
                auto p = make_prop();
                auto& old = cls.props[random.below(cls.props.size())];
                p.name = old.name;
                old = p;
                break;
            }
            case 7:
                if (random.one_in(4))
                    cls.flags = int(random.below(3));
                break;
            default: {
                auto& p = cls.props[random.below(cls.props.size())];
                p.flags ^= random.one_in(3)  ? RLM_PROPERTY_INDEXED
                           : random.one_in(3) ? RLM_PROPERTY_PRIMARY_KEY
                                              : RLM_PROPERTY_NULLABLE;
            }
        }
        // Links of classes that are gone.
        if (valid_props || !random.one_in(4)) {
            auto known = [&](const std::string& name) {
                return std::any_of(classes.begin(), classes.end(), [&](auto& c) { return c.name == name; });
            };
            for (auto& cls : classes) {
                auto gone = [&](auto& p) {
                    if (p.type == RLM_PROPERTY_TYPE_LINKING_OBJECTS) {
                        for (auto& c : classes)
                            for (auto& other : c.props)
                                if (c.name == p.target && other.name == p.origin && other.target == cls.name)
                                    return false;
                        return true;
                    }
                    return p.type == RLM_PROPERTY_TYPE_OBJECT && !known(p.target);
                };
                cls.props.erase(std::remove_if(cls.props.begin(), cls.props.end(), gone), cls.props.end());
            }
            classes.erase(std::remove_if(classes.begin(), classes.end(), [](auto& c) { return c.props.empty(); }), classes.end());
        }
    }

    /// If a set or dictionary becomes nullable, or not any more, C++ converts the refs of the sets as if they were values. So
    /// that depends on the type here.
    void fix_nullable()
    {
        for (auto& cls : classes)
            for (auto& p : cls.props)
                if ((p.collection == RLM_COLLECTION_TYPE_SET || p.collection == RLM_COLLECTION_TYPE_DICTIONARY) &&
                    p.type != RLM_PROPERTY_TYPE_MIXED && p.type != RLM_PROPERTY_TYPE_OBJECT)
                    p.flags = (p.flags & ~RLM_PROPERTY_NULLABLE) | (p.type % 2 ? RLM_PROPERTY_NULLABLE : 0);
    }

    bool is_valid()
    {
        auto schema = make_random_schema(classes);
        bool valid = schema && realm_schema_validate(schema.get(), RLM_SCHEMA_VALIDATION_BASIC);
        realm_clear_last_error();
        return valid;
    }

    Ptr<realm_schema_t> make_schema(bool change = true)
    {
        auto old = classes;
        for (size_t i = 0, n = change && !limit_versions ? random.below(4) : 0; i < n; ++i) {
            auto before = classes;
            change_schema();
            fix_nullable();
            // Mostly a schema that is valid.
            if (!random.one_in(12) && !is_valid())
                classes = before;
        }
        fix_nullable();
        for (auto& cls : classes) {
            std::printf("    class %s %d:", cls.name.c_str(), cls.flags);
            for (auto& p : cls.props)
                std::printf(" %s/%d/%d/%d/%s/%s", p.name.c_str(), int(p.type), int(p.collection), p.flags, p.target.c_str(),
                            p.origin.c_str());
            std::printf("\n");
        }
        std::printf("   ");
        auto schema = make_random_schema(classes);
        report(bool(schema));
        if (!is_valid())
            classes = old;
        if (!schema)
            return schema;
        if (random.one_in(3)) {
            uint64_t mode = random.below(8);
            std::printf(" validate %" PRIu64, mode);
            report(realm_schema_validate(schema.get(), mode));
        }
        return schema;
    }

    // ---- What a realm has ----

    void print_prop(const realm_property_info_t& p)
    {
        std::printf(" %s(%s)/%d/%d/%s/%s/%" PRId64 "/%d", p.name, p.public_name, int(p.type), int(p.collection_type), p.link_target,
                    p.link_origin_property_name, p.key, p.flags);
    }

    void print_schema(realm_t* realm)
    {
        size_t n = 0;
        std::printf("    schema version %" PRIu64 "\n", realm_get_schema_version(realm));
        std::vector<realm_class_key_t> keys(realm_get_num_classes(realm));
        report(realm_get_class_keys(realm, keys.data(), keys.size(), &n));
        for (auto key : keys) {
            realm_class_info_t info{};
            if (!report(realm_get_class(realm, key, &info)))
                continue;
            std::printf(" class %s \"%s\" %zu %zu key %u flags %d:", info.name, info.primary_key, info.num_properties,
                        info.num_computed_properties, info.key, info.flags);
            std::vector<realm_property_info_t> props(info.num_properties + info.num_computed_properties);
            std::vector<realm_property_key_t> prop_keys(props.size());
            report(realm_get_class_properties(realm, key, props.data(), props.size(), &n));
            report(realm_get_property_keys(realm, key, prop_keys.data(), prop_keys.size(), &n));
            for (size_t i = 0; i < props.size(); ++i) {
                print_prop(props[i]);
                check(props[i].key == prop_keys[i], "realm_get_property_keys");
            }
            std::printf("\n   ");
        }
        std::printf("\n");
    }

    std::vector<realm_property_info_t> properties_of(realm_t* realm, const std::string& cls)
    {
        bool found = false;
        realm_class_info_t info{};
        size_t n = 0;
        check(realm_find_class(realm, cls.c_str(), &found, &info), "realm_find_class");
        std::vector<realm_property_info_t> props(info.num_properties + info.num_computed_properties);
        // A class of the schema can be without a table.
        if (found && !realm_get_class_properties(realm, info.key, props.data(), props.size(), &n))
            realm_clear_last_error();
        props.resize(n);
        return props;
    }

    /// The name of a property with this type (if it is not -1), or any name if there is none.
    std::string some_property(realm_t* realm, const std::string& cls, const std::string& except, int type)
    {
        std::vector<std::string> names;
        for (auto& p : properties_of(realm, cls))
            if (p.name != except && (type == -1 || p.type == type))
                names.push_back(p.name);
        return names.empty() || random.one_in(8) ? prop_name() : names[random.below(names.size())];
    }

    void look_up(realm_t* realm)
    {
        auto name = class_name();
        bool found = false;
        realm_class_info_t info{};
        std::printf("  find %s", name.c_str());
        report(realm_find_class(realm, name.c_str(), &found, &info));
        std::printf(" %d %u", found, info.key);
        if (!found && !random.one_in(4)) {
            std::printf("\n");
            return;
        }
        realm_property_info_t p{};
        name = prop_name();
        found = false;
        report(realm_find_property(realm, info.key, name.c_str(), &found, &p));
        std::printf(" %d", found);
        if (found)
            print_prop(p);
        found = false;
        p = {};
        report(realm_find_property_by_public_name(realm, info.key, ("public " + name).c_str(), &found, &p));
        std::printf(" %d", found);
        if (found)
            print_prop(p);
        // The keys of other classes, or of none.
        auto key = random.one_in(3) ? int64_t(random.next()) : p.key;
        p = {};
        if (report(realm_get_property(realm, info.key, key, &p)))
            print_prop(p);
        std::printf("\n");
    }

    void print_versions(realm_t* realm)
    {
        realm_version_id_t version{};
        bool found = false;
        uint64_t count = 0;
        std::printf(" version");
        report(realm_get_version_id(realm, &found, &version));
        std::printf(" %d %" PRIu64 " %" PRIu64 " count", found, version.version, version.index);
        report(realm_get_num_versions(realm, &count));
        std::printf(" %" PRIu64 " writable %d frozen %d closed %d", count, realm_is_writable(realm), realm_is_frozen(realm),
                    realm_is_closed(realm));
    }

    // ---- Data ----

    /// Makes objects, and sets some of their properties.
    void fill(realm_t* realm, bool migration = false)
    {
        size_t n = 0;
        std::vector<realm_class_key_t> keys(realm_get_num_classes(realm));
        check(realm_get_class_keys(realm, keys.data(), keys.size(), &n), "realm_get_class_keys");
        if (keys.empty())
            return;
        for (size_t i = 0, count = 1 + random.below(4); i < count; ++i) {
            realm_class_info_t info{};
            if (!report(realm_get_class(realm, keys[random.below(keys.size())], &info)))
                continue;
            // The table does not have a new primary key before the end of the migration.
            if (migration && *info.primary_key)
                continue;
            std::vector<realm_property_info_t> props(info.num_properties + info.num_computed_properties);
            check(realm_get_class_properties(realm, info.key, props.data(), props.size(), &n), "realm_get_class_properties");
            std::printf("    create %s", info.name);
            Ptr<realm_object_t> obj;
            if (*info.primary_key) {
                bool found = false;
                realm_property_info_t p{};
                check(realm_find_property(realm, info.key, info.primary_key, &found, &p), "realm_find_property");
                auto id = value_for(p);
                obj = own(realm_object_find_with_primary_key(realm, info.key, id, &found));
                if (!obj) {
                    realm_clear_last_error();
                    obj = own(realm_object_create_with_primary_key(realm, info.key, id));
                }
            }
            else {
                obj = own(realm_object_create(realm, info.key));
            }
            if (report(bool(obj)) && (info.flags & RLM_CLASS_MASK) == RLM_CLASS_NORMAL) {
                for (auto& p : props)
                    if (random.one_in(2) && !(p.flags & RLM_PROPERTY_PRIMARY_KEY))
                        set(realm, obj.get(), p);
            }
            std::printf("\n");
        }
    }

    realm_value_t value_for(const realm_property_info_t& p)
    {
        auto type = p.type == RLM_PROPERTY_TYPE_MIXED ? KINDS[random.below(std::size(KINDS) - 2)].type : p.type;
        return (p.flags & RLM_PROPERTY_NULLABLE) && random.one_in(4) ? values.null() : values.get(type);
    }

    void set(realm_t* realm, realm_object_t* obj, const realm_property_info_t& p)
    {
        if (p.type == RLM_PROPERTY_TYPE_LINKING_OBJECTS)
            return;
        std::printf(" %s", p.name);
        realm_value_t v{};
        if (p.type == RLM_PROPERTY_TYPE_OBJECT) {
            bool found = false;
            realm_class_info_t target{};
            check(realm_find_class(realm, p.link_target, &found, &target), "realm_find_class");
            if (!found || (target.flags & RLM_CLASS_MASK) != RLM_CLASS_NORMAL)
                return;
            auto all = own(realm_object_find_all(realm, target.key));
            size_t count = 0;
            check(all && realm_results_count(all.get(), &count), "realm_object_find_all");
            if (count == 0)
                return;
            auto other = own(realm_results_get_object(all.get(), random.below(count)));
            v.type = RLM_TYPE_LINK;
            v.link = realm_object_as_link(other.get());
        }
        else {
            v = value_for(p);
            // A string that is too long for the index of a list damages the index in C++.
            if (v.type == RLM_TYPE_STRING && p.collection_type && (p.flags & RLM_PROPERTY_INDEXED) && v.string.size > 200)
                v.string.size = 100;
        }
        size_t ndx = 0;
        bool inserted = false;
        // In a migration, a new property does not have a key yet, so that there is an error.
        switch (p.collection_type) {
            case RLM_COLLECTION_TYPE_LIST: {
                auto list = own(realm_get_list(obj, p.key));
                report(list && realm_list_insert(list.get(), 0, v));
                break;
            }
            case RLM_COLLECTION_TYPE_SET: {
                auto set = own(realm_get_set(obj, p.key));
                report(set && realm_set_insert(set.get(), v, &ndx, &inserted));
                break;
            }
            case RLM_COLLECTION_TYPE_DICTIONARY: {
                auto dict = own(realm_get_dictionary(obj, p.key));
                report(dict && realm_dictionary_insert(dict.get(), values.of("key"), v, &ndx, &inserted));
                break;
            }
            default:
                report(realm_set_value(obj, p.key, v, false));
        }
    }

    // ---- Functions of the user ----

    /// What a function returns. If it fails it can say why.
    bool result(realm_userdata_t data)
    {
        bool ok = !random.one_in(8);
        if (!ok && random.one_in(2))
            realm_register_user_code_callback_error(data);
        return ok;
    }

    static bool migrate(realm_userdata_t data, realm_t* old_realm, realm_t* new_realm, const realm_schema_t* schema)
    {
        auto& self = *static_cast<UserData*>(data)->driver;
        std::printf("\n   migration %zu\n", static_cast<UserData*>(data)->number);
        self.print_schema(old_realm);
        self.print_schema(new_realm);
        if (!self.classes.empty() && self.random.one_in(2)) {
            auto cls = self.classes[self.random.below(self.classes.size())].name;
            auto from = self.some_property(old_realm, cls, "", -1);
            int type = -1;
            for (auto& p : self.properties_of(old_realm, cls))
                if (from == p.name && !self.random.one_in(3))
                    type = p.type;
            auto to = self.some_property(new_realm, cls, from, type);
            // C++ also renames a collection to a value of the same type, and then reads the refs of the one as the other.
            bool mixed_up = false;
            for (auto& p : self.properties_of(old_realm, cls))
                for (auto& q : self.properties_of(new_realm, cls))
                    mixed_up |= from == p.name && to == q.name && p.collection_type != q.collection_type;
            if (!mixed_up) {
                std::printf("    rename %s.%s to %s", cls.c_str(), from.c_str(), to.c_str());
                self.report(realm_schema_rename_property(new_realm, const_cast<realm_schema_t*>(schema), cls.c_str(), from.c_str(),
                                                         to.c_str()));
                std::printf("\n");
            }
        }
        if (self.random.one_in(4)) {
            auto cls = self.class_name();
            bool deleted = false;
            std::printf("    remove %s", cls.c_str());
            self.report(realm_remove_table(new_realm, cls.c_str(), &deleted));
            std::printf(" %d\n", deleted);
        }
        if (self.random.one_in(2))
            self.fill(new_realm, true);
        bool ok = self.result(data);
        std::printf("   migration returns %d;", ok);
        return ok;
    }

    static bool first_data(realm_userdata_t data, realm_t* realm)
    {
        auto& self = *static_cast<UserData*>(data)->driver;
        std::printf("\n   first data %zu\n", static_cast<UserData*>(data)->number);
        self.fill(realm);
        bool ok = self.result(data);
        std::printf("   first data returns %d;", ok);
        return ok;
    }

    static bool should_compact(realm_userdata_t data, uint64_t total, uint64_t used)
    {
        auto& self = *static_cast<UserData*>(data)->driver;
        bool compact = self.random.one_in(2);
        self.reopened |= compact;
        std::printf(" compact %zu? %" PRIu64 " %" PRIu64 " %d", static_cast<UserData*>(data)->number, total, used, compact);
        return compact;
    }

    static void on_change(realm_userdata_t data)
    {
        std::printf(" [changed %zu]", static_cast<UserData*>(data)->number);
    }

    static void on_schema(realm_userdata_t data, const realm_schema_t* schema)
    {
        std::printf(" [schema %zu valid %d]", static_cast<UserData*>(data)->number,
                    realm_schema_validate(schema, RLM_SCHEMA_VALIDATION_BASIC));
        realm_clear_last_error();
    }

    // ---- Operations ----

    Ptr<realm_config_t> make_random_config()
    {
        auto config = own(realm_config_new());
        auto c = config.get();
        realm_config_set_path(c, path.c_str());
        realm_config_set_scheduler(c, scheduler.get());
        realm_config_set_automatic_change_notifications(c, false);
        realm_config_set_cached(c, random.one_in(3));
        static const realm_schema_mode_e modes[] = {
            RLM_SCHEMA_MODE_AUTOMATIC,          RLM_SCHEMA_MODE_AUTOMATIC,         RLM_SCHEMA_MODE_AUTOMATIC,
            RLM_SCHEMA_MODE_AUTOMATIC,          RLM_SCHEMA_MODE_AUTOMATIC,         RLM_SCHEMA_MODE_IMMUTABLE,
            RLM_SCHEMA_MODE_READ_ONLY,          RLM_SCHEMA_MODE_SOFT_RESET_FILE,   RLM_SCHEMA_MODE_HARD_RESET_FILE,
            RLM_SCHEMA_MODE_ADDITIVE_DISCOVERED, RLM_SCHEMA_MODE_ADDITIVE_EXPLICIT, RLM_SCHEMA_MODE_MANUAL};
        auto mode = modes[random.below(std::size(modes))];
        // The other realms of the file must have the same mode, schema and version.
        bool same = false;
        for (int i = 0; i < 3; ++i) {
            if (realms[i] && !random.one_in(4)) {
                same = true;
                mode = realm_modes[i];
                classes = realm_classes[i];
                version = realm_versions[i];
            }
        }
        realm_config_set_schema_mode(c, mode);
        // If the schema has to be changed in the file, C++ adds the rest of the classes and properties to the new schema, and
        // then uses a list of changes with pointers into it. So only where the file is not changed.
        if ((mode == RLM_SCHEMA_MODE_IMMUTABLE || mode == RLM_SCHEMA_MODE_READ_ONLY) && random.one_in(2))
            realm_config_set_schema_subset_mode(c, realm_schema_subset_mode_e(random.below(4)));
        if (limit_versions && random.one_in(2))
            realm_config_set_max_number_of_active_versions(c, 2 + random.below(4));
        if (random.one_in(8))
            realm_config_set_automatic_backlink_handling(c, true);
        std::printf("    mode %d/%d subset %d cached %d versions %" PRIu64 "\n", int(mode), int(realm_config_get_schema_mode(c)),
                    int(realm_config_get_schema_subset_mode(c)), realm_config_get_cached(c),
                    realm_config_get_max_number_of_active_versions(c));
        if (!random.one_in(5)) {
            auto schema = make_schema(!same);
            if (schema) {
                version += versioned && !same && !limit_versions && !random.one_in(4);
                auto v = versioned && !same && !limit_versions && random.one_in(8) ? version - 1 : version;
                realm_config_set_schema(c, schema.get());
                realm_config_set_schema_version(c, v);
                auto again = own(realm_config_get_schema(c));
                std::printf(" version %" PRIu64 " schema %d", realm_config_get_schema_version(c), bool(again));
            }
            std::printf("\n");
        }
        bool migrates = mode == RLM_SCHEMA_MODE_AUTOMATIC || mode == RLM_SCHEMA_MODE_MANUAL;
        bool writes = mode != RLM_SCHEMA_MODE_IMMUTABLE && mode != RLM_SCHEMA_MODE_READ_ONLY;
        if (migrates ? !random.one_in(4) : random.one_in(12))
            realm_config_set_migration_function(c, migrate, user_data(), free_user_data);
        if (random.one_in(writes ? 2 : 12))
            realm_config_set_data_initialization_function(c, first_data, user_data(), free_user_data);
        // An immutable file has no lock for writes, but C++ uses it before it asks the function.
        if (random.one_in(4) && mode != RLM_SCHEMA_MODE_IMMUTABLE)
            realm_config_set_should_compact_on_launch_function(c, should_compact, user_data(), free_user_data);
        return config;
    }

    void open(int r)
    {
        std::printf("  open %d\n", r);
        auto config = make_random_config();
        std::printf("   open");
        auto mode = realm_config_get_schema_mode(config.get());
        reopened |= mode == RLM_SCHEMA_MODE_SOFT_RESET_FILE || mode == RLM_SCHEMA_MODE_HARD_RESET_FILE;
        auto realm = own(realm_open(config.get()));
        configs.push_back(std::move(config));
        report(bool(realm));
        std::printf("\n");
        if (!realm)
            return;
        for (auto& other : realms)
            std::printf("    equal %d", other && realm_equals(other.get(), realm.get()));
        std::printf("\n");
        print_schema(realm.get());
        realms[r] = std::move(realm);
        realm_modes[r] = mode;
        realm_classes[r] = classes;
        realm_versions[r] = version;
    }

    void close(int r)
    {
        std::printf("  close %d", r);
        drop_tokens(r);
        if (random.one_in(2)) {
            report(realm_close(realms[r].get()));
            print_versions(realms[r].get());
        }
        realms[r].reset();
        if (!realms[0] && !realms[1] && !realms[2])
            reopened = false;
        std::printf("\n");
    }

    void drop_tokens(int r)
    {
        auto of_realm = [&](auto& token) { return token.first == r; };
        tokens.erase(std::remove_if(tokens.begin(), tokens.end(), of_realm), tokens.end());
        refresh_tokens.erase(std::remove_if(refresh_tokens.begin(), refresh_tokens.end(), of_realm), refresh_tokens.end());
    }

    void update_schema(realm_t* realm)
    {
        std::printf("  update schema\n");
        auto schema = make_schema();
        if (!schema) {
            std::printf("\n");
            return;
        }
        std::printf("\n   update");
        if (random.one_in(4))
            report(realm_begin_write(realm));
        report(realm_update_schema(realm, schema.get()));
        if (realm_is_writable(realm))
            report(random.one_in(3) ? realm_rollback(realm) : realm_commit(realm));
        std::printf("\n");
        print_schema(realm);
    }

    void write(realm_t* realm)
    {
        std::printf("  write");
        if (!report(realm_begin_write(realm))) {
            std::printf("\n");
            return;
        }
        std::printf("\n");
        fill(realm);
        if (random.one_in(8)) {
            auto name = class_name();
            bool deleted = false;
            std::printf("    remove %s", name.c_str());
            report(realm_remove_table(realm, name.c_str(), &deleted));
            std::printf(" %d\n", deleted);
        }
        bool rollback = random.one_in(6);
        std::printf("   %s", rollback ? "rollback" : "commit");
        report(rollback ? realm_rollback(realm) : realm_commit(realm));
        print_versions(realm);
        std::printf("\n");
    }

    static void on_begin(realm_userdata_t data)
    {
        auto& self = *static_cast<UserData*>(data)->driver;
        auto realm = self.async_realm;
        --self.pending;
        std::printf("   begin %zu writable %d\n", static_cast<UserData*>(data)->number, realm_is_writable(realm));
        if (static_cast<UserData*>(data)->notify_only)
            self.open_write = true;
        else
            self.finish_async(realm);
    }

    void finish_async(realm_t* realm)
    {
        auto& self = *this;
        open_write = false;
        self.fill(realm);
        size_t end = self.random.below(6);
        unsigned id = 0;
        std::printf("   end %zu", end);
        if (end == 0) {
            self.report(realm_rollback(realm));
        }
        else if (end == 1 && !more_writes) {
            self.report(realm_commit(realm));
        }
        else {
            ++self.pending;
            if (!self.report(realm_async_commit(realm, on_commit, self.user_data(), free_user_data, self.random.one_in(2), &id)))
                --self.pending;
        }
        std::printf(" id %u\n", id);
    }

    static void on_commit(realm_userdata_t data, bool error, const char* what)
    {
        auto& self = *static_cast<UserData*>(data)->driver;
        --self.pending;
        std::printf("   committed %zu error %d %s\n", static_cast<UserData*>(data)->number, error, what ? what : "");
    }

    void write_async(realm_t* realm)
    {
        // The work for the scheduler stops the process if it finds a schema that does not fit.
        std::printf("  async refresh");
        if (!report(realm_refresh(realm, nullptr)) || limit_versions || reopened) {
            std::printf("\n");
            return;
        }
        async_realm = realm;
        std::vector<unsigned> ids;
        for (size_t i = 0, n = 1 + random.below(3); i < n; ++i) {
            unsigned id = 0;
            bool notify_only = random.one_in(3);
            std::printf(" begin");
            auto data = user_data();
            data->notify_only = notify_only;
            if (!report(realm_async_begin_write(realm, on_begin, data, free_user_data, notify_only, &id)))
                break;
            std::printf(" %u", id);
            ++pending;
            ids.push_back(id);
        }
        more_writes = ids.size() > 1;
        if (random.one_in(4)) {
            bool cancelled = false;
            auto id = ids.empty() || random.one_in(4) ? unsigned(random.below(20)) : ids[random.below(ids.size())];
            std::printf(" cancel %u", id);
            report(realm_async_cancel(realm, id, &cancelled));
            std::printf(" %d", cancelled);
            pending -= cancelled;
        }
        std::printf("\n");
        while (pending > 0 || open_write) {
            if (open_write)
                finish_async(realm);
            else
                check(queue.perform(), "asynchronous write");
        }
        // Another thread gives the lock back.
        for (int i = 0; realm_is_writable(realm); ++i) {
            check(i < 20000, "the write does not end");
            queue.perform_all();
            std::this_thread::sleep_for(std::chrono::milliseconds(1));
        }
        queue.perform_all();
        async_realm = nullptr;
    }

    void convert(realm_t* realm)
    {
        auto copy = path + ".copy";
        bool merge = random.one_in(4);
        std::printf("  convert %d", merge);
        // Merging needs a read transaction, and C++ does not check that there is one.
        report(realm_begin_read(realm));
        // With only a path, it opens the other file with the default scheduler, which Linux does not have.
        if (!merge && random.one_in(2)) {
            report(realm_convert_with_path(realm, copy.c_str(), {nullptr, 0}, merge));
        }
        else {
            auto config = make_config(copy.c_str(), RLM_SCHEMA_MODE_AUTOMATIC);
            report(realm_convert_with_config(realm, config.get(), merge));
        }
        std::printf("\n");
        {
            auto other = own(realm_open(make_config(copy.c_str(), RLM_SCHEMA_MODE_IMMUTABLE).get()));
            if (report(bool(other)))
                dump(other.get());
        }
        bool deleted = false;
        if (!random.one_in(3)) {
            report(realm_delete_files(copy.c_str(), &deleted));
            std::printf(" deleted %d", deleted);
        }
        std::printf("\n");
    }

    void observe(int r)
    {
        auto realm = realms[r].get();
        size_t kind = random.below(3);
        std::printf("  observe %zu %zu", kind, functions);
        auto data = user_data();
        if (kind == 0) {
            tokens.emplace_back(r, own(realm_add_realm_changed_callback(realm, on_change, data, free_user_data)));
            report(bool(tokens.back().second));
        }
        else if (kind == 1) {
            tokens.emplace_back(r, own(realm_add_schema_changed_callback(realm, on_schema, data, free_user_data)));
            report(bool(tokens.back().second));
        }
        else {
            auto token = own(realm_add_realm_refresh_callback(realm, on_change, data, free_user_data));
            std::printf(" token %d", bool(token));
            if (token)
                refresh_tokens.emplace_back(r, std::move(token));
        }
        std::printf("\n");
    }

    void freeze(realm_t* realm)
    {
        std::printf("  freeze");
        auto frozen = own(realm_freeze(realm));
        if (report(bool(frozen))) {
            print_versions(frozen.get());
            std::printf("\n");
            print_schema(frozen.get());
            report(realm_begin_write(frozen.get()));
            report(realm_close(frozen.get()));
        }
        std::printf("\n");
    }

    void step()
    {
        int r = int(random.below(3));
        auto realm = realms[r].get();
        if (!realm) {
            open(r);
            return;
        }
        std::printf(" realm %d\n", r);
        switch (random.below(20)) {
            case 0:
                close(r);
                break;
            case 1:
            case 2:
                // Without another realm, the next one can have another schema.
                for (int i = 0; i < 3; ++i)
                    if (realms[i])
                        close(i);
                break;
            case 3:
            case 4:
                // To reset the file, C++ replaces the schema, and then uses a list of changes with pointers into the old one.
                if (realm_modes[r] == RLM_SCHEMA_MODE_SOFT_RESET_FILE || realm_modes[r] == RLM_SCHEMA_MODE_HARD_RESET_FILE)
                    break;
                update_schema(realm);
                break;
            case 5:
            case 6:
                write_async(realm);
                break;
            case 7:
                convert(realm);
                break;
            case 8: {
                bool done = false;
                std::printf("  compact");
                report(realm_compact(realm, &done));
                std::printf(" %d\n", done);
                reopened |= done;
                break;
            }
            case 9:
            case 10:
                observe(r);
                break;
            case 11:
                if (tokens.size() > 0) {
                    std::printf("  drop\n");
                    tokens.erase(tokens.begin() + random.below(tokens.size()));
                }
                break;
            case 12:
                freeze(realm);
                break;
            case 13:
                look_up(realm);
                break;
            case 14: {
                auto config = make_config(path.c_str(), RLM_SCHEMA_MODE_AUTOMATIC);
                // `realm_get_persisted_schema_version` needs a default scheduler, which Linux does not have.
                std::printf("  upgrade %d\n", realm_config_needs_file_format_upgrade(config.get()));
                break;
            }
            case 15:
            case 16: {
                bool refreshed = false;
                std::printf("  refresh");
                report(realm_refresh(realm, &refreshed));
                std::printf(" %d", refreshed);
                print_versions(realm);
                std::printf("\n");
                print_schema(realm);
                break;
            }
            default:
                write(realm);
        }
        queue.perform_all();
    }

    /// What can be read from a config, also what the realms here do not use.
    void check_config()
    {
        auto config = own(realm_config_new());
        auto c = config.get();
        auto print = [&] {
            uint8_t key[64] = {};
            size_t size = realm_config_get_encryption_key(c, key);
            std::printf("  config \"%s\" \"%s\" key %zu %d %d version %" PRIu64 " mode %d subset %d flags %d%d%d%d%d versions %" PRIu64
                        " schema %d\n",
                        realm_config_get_path(c), realm_config_get_fifo_path(c), size, key[0], key[63],
                        realm_config_get_schema_version(c), int(realm_config_get_schema_mode(c)),
                        int(realm_config_get_schema_subset_mode(c)), realm_config_get_disable_format_upgrade(c),
                        realm_config_get_automatic_change_notifications(c), realm_config_get_in_memory(c),
                        realm_config_get_cached(c), realm_config_get_force_sync_history(c),
                        realm_config_get_max_number_of_active_versions(c), bool(own(realm_config_get_schema(c))));
        };
        print();
        for (int i = 0; i < 3; ++i) {
            realm_config_set_path(c, values.strings[4 * random.below(16)].c_str());
            realm_config_set_fifo_path(c, values.strings[4 * random.below(16)].c_str());
            uint8_t key[65];
            for (auto& byte : key)
                byte = uint8_t(random.next());
            static const size_t sizes[] = {0, 10, 64, 64, 65};
            std::printf("  key");
            report(realm_config_set_encryption_key(c, key, sizes[random.below(5)]));
            std::printf("\n");
            realm_config_set_schema_version(c, random.next());
            realm_config_set_schema_mode(c, realm_schema_mode_e(random.below(8)));
            realm_config_set_schema_subset_mode(c, realm_schema_subset_mode_e(random.below(4)));
            realm_config_set_disable_format_upgrade(c, random.one_in(2));
            realm_config_set_automatic_change_notifications(c, random.one_in(2));
            realm_config_set_in_memory(c, random.one_in(2));
            realm_config_set_cached(c, random.one_in(2));
            realm_config_set_force_sync_history(c, random.one_in(2));
            realm_config_set_max_number_of_active_versions(c, random.next());
            realm_config_set_schema(c, random.one_in(2) ? make_random_schema(classes).get() : nullptr);
            realm_clear_last_error();
            // The same data twice, and functions that are replaced.
            auto data = user_data();
            realm_config_set_migration_function(c, migrate, data, free_user_data);
            realm_config_set_data_initialization_function(c, first_data, data, free_user_data);
            realm_config_set_should_compact_on_launch_function(c, random.one_in(2) ? should_compact : nullptr, user_data(),
                                                               free_user_data);
            print();
        }
        auto copy = own(realm_clone(c));
        std::printf("  clone");
        report(bool(copy));
        std::printf(" equal %d\n", realm_equals(c, c));
    }

    /// Two realms with notifications from the other threads. When these come is not known, so it only prints the sums.
    void run_automatic()
    {
        auto file = path + ".auto";
        realm_delete_files(file.c_str(), nullptr);
        Classes one{{"A", RLM_CLASS_NORMAL, {{"n", RLM_PROPERTY_TYPE_INT}}}};
        auto schema = make_random_schema(one);
        Ptr<realm_t> two[2];
        for (auto& realm : two) {
            auto config = make_config(file.c_str(), RLM_SCHEMA_MODE_AUTOMATIC);
            realm_config_set_scheduler(config.get(), scheduler.get());
            realm_config_set_automatic_change_notifications(config.get(), true);
            realm_config_set_schema(config.get(), schema.get());
            realm_config_set_schema_version(config.get(), 0);
            realm = own(realm_open(config.get()));
            check(bool(realm), "realm_open");
        }
        struct Sums {
            size_t deleted = 0, inserted = 0, changed = 0;
        } sums;
        bool found = false;
        realm_class_info_t info{};
        check(realm_find_class(two[1].get(), "A", &found, &info) && found, "realm_find_class");
        realm_property_info_t n{};
        check(realm_find_property(two[1].get(), info.key, "n", &found, &n) && found, "realm_find_property");
        auto all = own(realm_object_find_all(two[1].get(), info.key));
        auto token = own(realm_results_add_notification_callback(
            all.get(), &sums, nullptr, nullptr, [](realm_userdata_t data, const realm_collection_changes_t* changes) {
                size_t del = 0, ins = 0, mod = 0;
                realm_collection_changes_get_num_changes(changes, &del, &ins, &mod, nullptr, nullptr, nullptr);
                auto& sums = *static_cast<Sums*>(data);
                sums.deleted += del;
                sums.inserted += ins;
                sums.changed += mod;
            }));
        check(bool(token), "realm_results_add_notification_callback");
        size_t made = 0;
        for (int i = 0; i < 4; ++i) {
            size_t count = 1 + random.below(5);
            check(realm_begin_write(two[0].get()), "realm_begin_write");
            for (size_t j = 0; j < count; ++j)
                check(bool(own(realm_object_create(two[0].get(), info.key))), "realm_object_create");
            check(realm_commit(two[0].get()), "realm_commit");
            made += count;
            // The first call has no changes, so an object from before that is not in the sum.
            size_t size = 0;
            for (int tries = 0; size != made; ++tries) {
                check(tries < 20000, "no notification");
                queue.perform_all();
                check(realm_results_count(all.get(), &size), "realm_results_count");
                std::this_thread::sleep_for(std::chrono::milliseconds(1));
            }
        }
        check(sums.inserted <= made && !sums.deleted && !sums.changed, "sums of the changes");
        std::printf("  automatic: %zu objects came\n", made);
        token.reset();
        all.reset();
        for (auto& realm : two)
            check(realm_close(realm.get()), "realm_close");
        queue.perform_all();
        realm_delete_files(file.c_str(), nullptr);
    }

    /// One of several schedulers, with realms of the same file on them.
    struct SchedulerData {
        int id;
        int thread;
        bool here;
    };

    Ptr<realm_scheduler_t> random_scheduler(SchedulerData* data)
    {
        bool frees = !random.one_in(5), same = !random.one_in(4), delivers = !random.one_in(4), no_thread = random.one_in(8);
        std::printf("scheduler %d thread %d here %d free %d same %d delivers %d no thread %d", data->id, data->thread, data->here,
                    frees, same, delivers, no_thread);
        return own(realm_scheduler_new(
            data,
            frees ? [](realm_userdata_t data) { std::printf(" [free %d]", static_cast<SchedulerData*>(data)->id); }
                  : realm_free_userdata_func_t(nullptr),
            [](realm_userdata_t data, realm_work_queue_t* work) {
                std::printf(" [notify %d]", static_cast<SchedulerData*>(data)->id);
                realm_scheduler_perform_work(work);
            },
            no_thread ? realm_scheduler_is_on_thread_func_t(nullptr)
                      : [](realm_userdata_t data) { return static_cast<SchedulerData*>(data)->here; },
            same ? [](const realm_userdata_t a, const realm_userdata_t b) {
                auto x = static_cast<const SchedulerData*>(a), y = static_cast<const SchedulerData*>(b);
                std::printf(" [same %d %d]", x->id, y->id);
                return x->thread == y->thread;
            } : realm_scheduler_is_same_as_func_t(nullptr),
            delivers ? [](realm_userdata_t) { return true; } : realm_scheduler_can_deliver_notifications_func_t(nullptr)));
    }

    void run_schedulers()
    {
        auto file = path + ".sched";
        realm_delete_files(file.c_str(), nullptr);
        auto schema = make_random_schema({{"A", RLM_CLASS_NORMAL, {{"n", RLM_PROPERTY_TYPE_INT}}}});
        std::deque<SchedulerData> datas;
        Ptr<realm_scheduler_t> schedulers[4];
        Ptr<realm_t> opened[4];
        Ptr<realm_thread_safe_reference_t> reference;
        std::shared_ptr<void> natives[2];
        auto print_equals = [&](const void* one, auto& all) {
            std::printf(" equal");
            for (auto& other : all)
                std::printf(" %d", other && realm_equals(one, other.get()));
        };
        std::printf("schedulers\n");
        for (int i = 0; i < 100; ++i) {
            auto& scheduler = schedulers[random.below(4)];
            auto& realm = opened[random.below(4)];
            std::printf("  ");
            switch (random.below(11)) {
                case 0:
                case 1:
                    datas.push_back({int(datas.size()), int(random.below(3)), !random.one_in(6)});
                    scheduler = random_scheduler(&datas.back());
                    print_equals(scheduler.get(), schedulers);
                    break;
                case 2:
                    if (!scheduler)
                        break;
                    std::printf("clone");
                    schedulers[random.below(4)] = own(static_cast<realm_scheduler_t*>(realm_clone(scheduler.get())));
                    print_equals(scheduler.get(), schedulers);
                    std::printf(" realm %d", realm && realm_equals(scheduler.get(), realm.get()));
                    break;
                case 3:
                    std::printf("release");
                    scheduler.reset();
                    break;
                case 4:
                case 5: {
                    if (!scheduler)
                        break;
                    bool cached = !random.one_in(3);
                    std::printf("open cached %d", cached);
                    auto config = make_config(file.c_str(), RLM_SCHEMA_MODE_AUTOMATIC);
                    realm_config_set_scheduler(config.get(), scheduler.get());
                    realm_config_set_cached(config.get(), cached);
                    realm_config_set_schema(config.get(), schema.get());
                    realm_config_set_schema_version(config.get(), 0);
                    auto next = own(realm_open(config.get()));
                    if (report(bool(next)))
                        print_equals(next.get(), opened);
                    realm = std::move(next);
                    break;
                }
                case 6:
                    // To resolve a reference to a closed realm stops the process.
                    if (!realm || reference)
                        break;
                    std::printf("close");
                    report(realm_close(realm.get()));
                    break;
                case 7: {
                    if (!realm)
                        break;
                    std::printf("use");
                    bool changed = false;
                    if (report(realm_begin_write(realm.get())))
                        report(realm_commit(realm.get()));
                    report(realm_refresh(realm.get(), &changed));
                    std::printf(" %d", changed);
                    break;
                }
                case 8: {
                    // The pointer that a wrapper gets for its own C++ code keeps the realm.
                    if (!realm)
                        break;
                    auto& native = natives[random.below(2)];
                    std::printf("native pointer");
                    _realm_get_native_ptr(realm.get(), &native, sizeof(native));
                    std::printf(" %d", bool(native));
                    break;
                }
                case 9: {
                    auto& native = natives[random.below(2)];
                    if (!native)
                        break;
                    std::printf("from native pointer");
                    if (random.one_in(4)) {
                        native.reset();
                        break;
                    }
                    auto next = own(_realm_from_native_ptr(&native, sizeof(native)));
                    print_equals(next.get(), opened);
                    std::printf(" closed %d", realm_is_closed(next.get()));
                    realm = std::move(next);
                    break;
                }
                default:
                    if (reference && scheduler) {
                        std::printf("resolve");
                        auto next = own(realm_from_thread_safe_reference(reference.get(), scheduler.get()));
                        reference.reset();
                        if (report(bool(next)))
                            print_equals(next.get(), opened);
                        realm = std::move(next);
                    }
                    else if (!reference && realm && !realm_is_closed(realm.get())) {
                        std::printf("reference");
                        reference = own(realm_create_thread_safe_reference(realm.get()));
                        report(bool(reference));
                    }
            }
            std::printf("\n");
        }
        reference.reset();
        for (auto& native : natives)
            native.reset();
        for (auto& realm : opened)
            realm.reset();
        for (auto& scheduler : schedulers)
            scheduler.reset();
        std::printf("\n");
        realm_delete_files(file.c_str(), nullptr);
    }

    void run(size_t operations)
    {
        check_config();
        run_schedulers();
        run_automatic();
        for (size_t i = 0; i < operations; ++i)
            step();
        for (int r = 0; r < 3; ++r)
            if (realms[r])
                close(r);
        queue.perform_all();
    }
};

int run(uint64_t seed, size_t operations, const char* path)
{
    realm_delete_files(path, nullptr);
    realm_delete_files((std::string(path) + ".copy").c_str(), nullptr);
    Driver driver(seed, path);
    driver.run(operations);
    driver.queue.perform_all();
    // There is always a file, also if the last one was deleted.
    auto realm = own(realm_open(make_config(path, RLM_SCHEMA_MODE_AUTOMATIC).get()));
    check(bool(realm), "realm_open");
    check(realm_begin_read(realm.get()), "realm_begin_read");
    dump(realm.get());
    check(realm_close(realm.get()), "realm_close");
    return 0;
}

} // namespace

int main(int argc, char** argv)
{
    return probe_main(argc, argv, run);
}
