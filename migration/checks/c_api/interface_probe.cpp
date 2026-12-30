// Drives the parts of the C API that belong to no class of realm-core: errors, the log, and what works for every handle.
//
//   interface_probe run <seed> <operations> <new.realm>   random operations, prints the outcome of each
//   interface_probe dump <file.realm>                     prints the whole content of a file
//
// It also calls the functions that no other probe calls. These are left out: the ones
// that give the property of a collection end the program with "Not implemented yet", and `realm_scheduler_make_default`
// and `realm_get_persisted_schema_version` need a scheduler of the platform, which Linux does not have. For how it is used see `api-check` in the Makefile.

#include "probe.hpp"

#include <new>
#include <stdexcept>
#include <thread>
#include <typeinfo>

namespace {

struct CustomError : std::exception {
    const char* what() const noexcept override
    {
        return "an exception class of the user";
    }
};

/// Whether `what()` runs while the exception is handled.
struct ActiveError : std::exception {
    const char* what() const noexcept override
    {
        return std::current_exception() ? "a handler is active" : "no handler is active";
    }
};

int USER_ERROR;

void print_error_struct(const realm_error_t& e)
{
    std::printf(" error %d/%u \"%s\" path %s%s", int(e.error), unsigned(e.categories), e.message ? e.message : "(null)",
                e.path ? e.path : "(null)", e.user_code_error == &USER_ERROR ? " of the user" : e.user_code_error ? " ?" : "");
}

void print_last_error()
{
    realm_error_t err{};
    if (realm_get_last_error(&err))
        print_error_struct(err);
    else
        std::printf(" no error");
}

using Throw = void (*)();
constexpr Throw THROWS[] = {
    [] {},
    [] { throw std::invalid_argument("std invalid argument"); },
    [] { throw std::out_of_range("std out of range, too long for the place in the string"); },
    [] { throw std::logic_error("std logic"); },
    [] { throw std::domain_error("a logic_error"); },
    [] { throw std::runtime_error("std runtime"); },
    [] { throw std::range_error("a runtime_error"); },
    [] { throw std::runtime_error(""); },
    [] { throw std::runtime_error("a message that is much longer than the one before, so that it needs another block of memory"); },
    [] { throw std::bad_alloc(); },
    [] { throw std::bad_cast(); },
    [] { throw CustomError(); },
    [] { throw ActiveError(); },
    [] { throw 42; },
    [] { throw "a string"; },
};

// ---- The log ----

struct LogUser {
    int number;
    bool prints;
};
LogUser LOG_USERS[] = {{0, true}, {1, true}, {2, false}};

void log_callback(realm_userdata_t user, const char* category, realm_log_level_e level, const char* message)
{
    if (user && !static_cast<LogUser*>(user)->prints)
        return;
    // The other messages have times, paths or numbers of threads.
    std::string text = message;
    size_t start = text.find("Query count");
    text = start == std::string::npos ? "..." : text.substr(start);
    std::printf("  log %d %s %d %s\n", user ? static_cast<LogUser*>(user)->number : -1, category, int(level), text.c_str());
}

void free_log_user(realm_userdata_t user)
{
    std::printf(" free user %d", user ? static_cast<LogUser*>(user)->number : -1);
}

const char* const LEVELS[] = {"all", "trace", "debug", "detail", "info", "warn", "error", "fatal", "off"};

// ---- The driver ----

struct Any {
    const char* name;
    /// It has a realm, so it can be sent to another thread.
    bool has_realm;
    Ptr<void> handle;
};

struct Driver {
    Random random;
    Values values{random};
    std::vector<const char*> categories;
    std::vector<realm_property_info_t> props;
    realm_class_key_t cls = 0;
    Ptr<realm_schema_t> schema;
    Ptr<realm_t> realm;
    Ptr<realm_t> frozen;
    std::vector<Any> handles;
    std::vector<Ptr<realm_async_error_t>> errors;
    int64_t next_id = 0;

    explicit Driver(uint64_t seed)
        : random{seed}
    {
    }

    const realm_property_info_t& prop(const char* name)
    {
        for (auto& p : props) {
            if (std::strcmp(p.name, name) == 0)
                return p;
        }
        fail(name);
    }

    const realm_property_info_t& any_prop(realm_collection_type_e collection)
    {
        for (;;) {
            auto& p = props[random.below(props.size())];
            if (p.collection_type == collection)
                return p;
        }
    }

    Ptr<realm_object_t> object(realm_t* in)
    {
        auto all = own(realm_object_find_all(in, cls));
        check(bool(all), "realm_object_find_all");
        size_t count = 0;
        check(realm_results_count(all.get(), &count) && count > 0, "realm_results_count");
        return own(realm_results_get_object(all.get(), random.below(count)));
    }

    // ---- Errors ----

    /// Makes an error of the port, one of them with a path.
    void library_error()
    {
        realm_value_t v{};
        realm_object_t* obj = nullptr;
        switch (random.below(6)) {
            case 0: {
                auto config = make_config("/no such directory/file.realm", RLM_SCHEMA_MODE_AUTOMATIC);
                std::printf("open %d", bool(own(realm_open(config.get()))));
                break;
            }
            case 1:
                obj = realm_get_object(realm.get(), cls, 123456789);
                std::printf("get object %d", bool(own(obj)));
                break;
            case 2:
                std::printf("begin read twice %d", realm_commit(realm.get()));
                break;
            case 3:
                std::printf("get value %d", realm_get_value(object(realm.get()).get(), 77, &v));
                break;
            case 4:
                std::printf("parse %d", bool(own(realm_query_parse(realm.get(), cls, "nothing == 1", 0, nullptr))));
                break;
            default: {
                realm_property_info_t info{};
                std::printf("get property %d", realm_get_property(realm.get(), cls, 1234567, &info));
            }
        }
    }

    void error()
    {
        switch (random.below(12)) {
            case 0:
                std::printf("clear %d", realm_clear_last_error());
                break;
            case 1:
                library_error();
                break;
            case 2:
                std::printf("user error");
                realm_register_user_code_callback_error(&USER_ERROR);
                break;
            case 3: {
                // It is of one thread.
                size_t which = random.below(std::size(THROWS));
                std::printf("other thread %zu", which);
                std::thread([which] {
                    print_last_error();
                    std::printf(" then %d", realm_wrap_exceptions(THROWS[which]));
                    print_last_error();
                    std::printf(" and here");
                }).join();
                break;
            }
            case 4:
            case 5: {
                auto err = own(realm_get_last_error_as_async_error());
                std::printf("async error %d", bool(err));
                if (err)
                    errors.push_back(std::move(err));
                if (errors.size() > 6)
                    errors.erase(errors.begin() + random.below(errors.size()));
                break;
            }
            case 6: {
                if (errors.empty())
                    break;
                size_t a = random.below(errors.size()), b = random.below(errors.size());
                auto copy = own(static_cast<realm_async_error_t*>(realm_clone(errors[a].get())));
                std::printf("async %zu: copy equal %d, equal to %zu %d", a, realm_equals(copy.get(), errors[a].get()), b,
                            realm_equals(errors[a].get(), errors[b].get()));
                realm_error_t err{};
                if (random.one_in(2))
                    errors[a] = std::move(copy);
                std::printf(" get %d", realm_get_async_error(errors[a].get(), &err));
                print_error_struct(err);
                std::printf(" null %d", realm_get_async_error(nullptr, &err));
                std::printf(", last");
                break;
            }
            default: {
                size_t which = random.below(std::size(THROWS));
                std::printf("throw %zu: %d", which, realm_wrap_exceptions(THROWS[which]));
            }
        }
        print_last_error();
        std::printf("\n");
    }

    // ---- The log ----

    void log()
    {
        auto category = categories[random.below(categories.size())];
        auto level = realm_log_level_e(random.below(std::size(LEVELS)));
        switch (random.below(8)) {
            case 0:
                std::printf("log level %s\n", LEVELS[level]);
                realm_set_log_level(level);
                break;
            case 1:
            case 2:
            case 3:
                std::printf("log level of %s %s, was %d\n", category, LEVELS[level],
                            int(realm_set_log_level_category(category, level)));
                break;
            case 4: {
                std::printf("log callback");
                size_t user = random.below(std::size(LOG_USERS) + 1);
                void* data = user == std::size(LOG_USERS) ? nullptr : &LOG_USERS[user];
                realm_set_log_callback(random.one_in(4) ? nullptr : log_callback, data,
                                       random.one_in(3) ? nullptr : free_log_user);
                std::printf("\n");
                break;
            }
            case 5: {
                size_t room = random.below(categories.size() + 3);
                std::vector<const char*> names(room + 1, "none");
                size_t n = realm_get_category_names(room, names.data());
                std::printf("category names %zu: %zu", room, n);
                for (auto name : names)
                    std::printf(" %s", name);
                std::printf("\n");
                break;
            }
            default: {
                std::printf("query\n");
                auto query = own(realm_query_parse(realm.get(), cls, "_id > 3", 0, nullptr));
                size_t n = 0;
                check(query && realm_query_count(query.get(), &n), "realm_query_count");
                std::printf(" found %zu\n", n);
            }
        }
        std::printf(" levels");
        for (auto name : categories)
            std::printf(" %d", int(realm_get_log_level_category(name)));
        std::printf("\n");
    }

    // ---- All kinds of handles ----

    void add()
    {
        realm_t* in = random.one_in(3) ? frozen.get() : realm.get();
        auto obj = object(in);
        Any h{"", true, nullptr};
        auto set = [&](const char* name, void* handle, bool has_realm = true) {
            h.name = name;
            h.has_realm = has_realm;
            h.handle.reset(handle);
        };
        switch (random.below(12)) {
            case 0:
                set("config", realm_config_new(), false);
                break;
            case 1:
                // It points into its realm, and the frozen one can be gone.
                set("schema", realm_get_schema(realm.get()), false);
                break;
            case 2:
                set("scheduler", make_scheduler().release(), false);
                break;
            case 3:
                set("async error", realm_wrap_exceptions(THROWS[1]) ? nullptr : realm_get_last_error_as_async_error(), false);
                realm_clear_last_error();
                break;
            case 4:
                set("realm", realm_clone(in));
                break;
            case 5:
                set("object", obj.release());
                break;
            case 6:
                set("list", realm_get_list(obj.get(), any_prop(RLM_COLLECTION_TYPE_LIST).key));
                break;
            case 7:
                set("set", realm_get_set(obj.get(), any_prop(RLM_COLLECTION_TYPE_SET).key));
                break;
            case 8:
                set("dictionary", realm_get_dictionary(obj.get(), any_prop(RLM_COLLECTION_TYPE_DICTIONARY).key));
                break;
            case 9:
                set("query", realm_query_parse(in, cls, "_id > 1", 0, nullptr));
                break;
            case 10:
                set("results", realm_object_find_all(in, cls));
                break;
            default: {
                auto list = own(realm_get_list(obj.get(), prop("list_int").key));
                set("results of a list", realm_list_to_results(list.get()));
            }
        }
        std::printf("new %s", h.name);
        if (!h.handle) {
            print_error();
            std::printf("\n");
            return;
        }
        std::printf(" frozen %d\n", realm_is_frozen(h.handle.get()));
        realm_clear_last_error();
        handles.push_back(std::move(h));
        if (handles.size() > 12)
            handles.erase(handles.begin() + random.below(handles.size()));
    }

    void use()
    {
        if (handles.empty())
            return add();
        size_t i = random.below(handles.size()), j = random.below(handles.size());
        auto& a = handles[i];
        auto& b = handles[j];
        realm_clear_last_error();
        switch (random.below(4)) {
            case 0: {
                auto copy = own(realm_clone(a.handle.get()));
                std::printf("copy of %s %d", a.name, bool(copy));
                if (copy)
                    std::printf(" equal %d frozen %d", realm_equals(copy.get(), a.handle.get()), realm_is_frozen(copy.get()));
                break;
            }
            case 1:
                std::printf("equal %s %s %d null %d %d %d", a.name, b.name, realm_equals(a.handle.get(), b.handle.get()),
                            realm_equals(a.handle.get(), nullptr), realm_equals(nullptr, a.handle.get()),
                            realm_equals(nullptr, nullptr));
                break;
            default:
                std::printf("reference to %s", a.name);
                // Without a realm it is an error.
                std::printf(" %d", bool(own(realm_create_thread_safe_reference(a.handle.get()))));
        }
        print_last_error();
        realm_clear_last_error();
        std::printf("\n");
    }

    // ---- Functions that no other probe calls ----

    void aggregate()
    {
        auto obj = object(realm.get());
        bool of_list = random.one_in(2);
        Ptr<realm_results_t> results;
        realm_property_key_t key = 0;
        if (of_list) {
            auto& p = any_prop(RLM_COLLECTION_TYPE_LIST);
            std::printf("aggregates of %s", p.name);
            auto list = own(realm_get_list(obj.get(), p.key));
            results = own(realm_list_to_results(list.get()));
        }
        else {
            auto& p = random.one_in(4) ? any_prop(RLM_COLLECTION_TYPE_LIST) : any_prop(RLM_COLLECTION_TYPE_NONE);
            key = p.key;
            std::printf("aggregates of the objects %s", p.name);
            results = own(realm_object_find_all(realm.get(), cls));
        }
        check(bool(results), "results");
        using Function = bool (*)(realm_results_t*, realm_property_key_t, realm_value_t*, bool*);
        for (Function f : {Function(realm_results_min), Function(realm_results_max), Function(realm_results_sum),
                           Function(realm_results_average)}) {
            realm_value_t v{};
            bool found = false;
            std::printf(" |");
            if (f(results.get(), key, &v, &found)) {
                std::printf(" %d ", found);
                print_value(v);
            }
            else {
                print_error();
            }
        }
        std::printf("\n");
    }

    void read()
    {
        realm_t* in = random.one_in(3) ? frozen.get() : realm.get();
        auto obj = object(in);
        switch (random.below(5)) {
            case 0: {
                // C++ checks no index, and leaves the type of the value as it is for a set.
                size_t ndx = random.below(props.size());
                while (props[ndx].collection_type == RLM_COLLECTION_TYPE_SET)
                    ndx = random.below(props.size());
                realm_value_t v{};
                std::printf("value of property %zu", ndx);
                if (realm_get_value_by_property_index(obj.get(), ndx, &v)) {
                    std::printf(" ");
                    print_value(v);
                }
                else {
                    print_error();
                }
                std::printf("\n");
                return;
            }
            case 1: {
                auto list = own(realm_get_list(obj.get(), prop("list_mixed").key));
                auto results = own(realm_list_to_results(list.get()));
                size_t count = 0;
                check(realm_results_count(results.get(), &count), "realm_results_count");
                size_t ndx = random.below(count + 1);
                std::printf("results %zu of %zu as a list", ndx, count);
                if (auto inner = own(realm_results_get_list(results.get(), ndx)))
                    print_list(inner.get(), 1);
                else
                    print_error();
                std::printf(" as a dictionary");
                if (auto inner = own(realm_results_get_dictionary(results.get(), ndx)))
                    print_dictionary(inner.get(), 1);
                else
                    print_error();
                std::printf("\n");
                return;
            }
            case 2: {
                if (!random.one_in(4))
                    return aggregate();
                auto a = own(realm_get_schema(realm.get())), b = own(realm_get_schema(frozen.get()));
                std::printf("schemas equal %d %d", realm_equals(a.get(), b.get()), realm_equals(a.get(), schema.get()));
                std::printf(" valid %d", realm_schema_validate(a.get(), RLM_SCHEMA_VALIDATION_BASIC));
                realm_clear_last_error();
                std::printf("\n");
                return;
            }
            default:
                aggregate();
        }
    }

    void write()
    {
        std::printf("write\n");
        check(realm_begin_write(realm.get()), "realm_begin_write");
        if (next_id < 6 || random.one_in(5)) {
            auto obj = own(realm_object_create_with_primary_key(realm.get(), cls, values.of(next_id++)));
            check(bool(obj), "realm_object_create_with_primary_key");
            values.links.push_back(values.null());
            values.links.back().type = RLM_TYPE_LINK;
            values.links.back().link = realm_object_as_link(obj.get());
        }
        for (int i = 0; i < 6; ++i) {
            auto obj = object(realm.get());
            auto& p = any_prop(RLM_COLLECTION_TYPE_LIST);
            if (std::strcmp(p.name, "list_embedded") == 0)
                continue;
            auto list = own(realm_get_list(obj.get(), p.key));
            if (p.type == RLM_PROPERTY_TYPE_MIXED && random.one_in(2)) {
                auto value = values.of(values.integer());
                if (random.one_in(2)) {
                    auto inner = own(realm_list_insert_list(list.get(), 0));
                    check(inner && realm_list_insert(inner.get(), 0, value), "realm_list_insert_list");
                }
                else {
                    auto inner = own(realm_list_insert_dictionary(list.get(), 0));
                    check(inner && realm_dictionary_insert(inner.get(), values.of(values.strings[8]), value, nullptr, nullptr),
                          "realm_list_insert_dictionary");
                }
                continue;
            }
            if (!realm_list_insert(list.get(), 0, values.get(p.type)))
                realm_clear_last_error();
            auto mixed = values.get(RLM_PROPERTY_TYPE_MIXED);
            check(realm_set_value(obj.get(), prop("mixed").key, mixed, false), "realm_set_value");
        }
        check(realm_commit(realm.get()), "realm_commit");
        if (!frozen || random.one_in(3)) {
            frozen = own(realm_freeze(realm.get()));
            check(bool(frozen), "realm_freeze");
            // The first read opens the version, so it has to come before the next write.
            size_t count = 0;
            check(realm_get_num_objects(frozen.get(), cls, &count), "realm_get_num_objects");
        }
    }

    void run(size_t operations)
    {
        for (int i = 0; i < 6; ++i)
            write();
        for (size_t i = 0; i < operations; ++i) {
            switch (random.below(12)) {
                case 0:
                case 1:
                case 2:
                    error();
                    break;
                case 3:
                case 4:
                    log();
                    break;
                case 5:
                    add();
                    break;
                case 6:
                case 7:
                    use();
                    break;
                case 8:
                    if (random.one_in(2))
                        write();
                    break;
                default:
                    read();
            }
        }
        realm_set_log_callback(nullptr, nullptr, nullptr);
        realm_set_log_level(RLM_LOG_LEVEL_OFF);
        std::printf("\n");
        handles.clear();
        errors.clear();
        frozen.reset();
    }
};

int run(uint64_t seed, size_t operations, const char* path)
{
    realm_delete_files(path, nullptr);
    int major = 0, minor = 0, patch = 0;
    const char* extra = nullptr;
    realm_get_library_version_numbers(&major, &minor, &patch, &extra);
    std::printf("version %s: %d %d %d \"%s\"\n", realm_get_library_version(), major, minor, patch, extra);
    realm_release(nullptr);
    realm_free(nullptr);
    realm_free(std::malloc(24));

    Driver driver(seed);
    driver.categories.resize(realm_get_category_names(0, nullptr));
    check(realm_get_category_names(driver.categories.size(), driver.categories.data()) == driver.categories.size(),
          "realm_get_category_names");
    std::printf("empty:");
    print_last_error();
    std::printf(" frozen scheduler %d", realm_scheduler_get_frozen() != nullptr); // always null
    std::printf(" async %d clear %d\n", bool(own(realm_get_last_error_as_async_error())), realm_clear_last_error());

    auto props = make_properties();
    driver.schema = make_schema(props);
    auto config = make_config(path, RLM_SCHEMA_MODE_AUTOMATIC);
    realm_config_set_schema(config.get(), driver.schema.get());
    realm_config_set_schema_version(config.get(), 1 + seed % 3);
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
