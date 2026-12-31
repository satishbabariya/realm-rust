// Times common operations of the public C API.
//
//   speed_probe <new.realm> <objects> [<part of a name>]
//
// It prints the best time of each operation in milliseconds. With a third argument it repeats the first operation with that in
// its name for two seconds, which is for a profiler. See `speed` in the Makefile, which compares both stacks.

#include "probe.hpp"

#include <algorithm>
#include <chrono>
#include <functional>

namespace {

using Clock = std::chrono::steady_clock;
using Milliseconds = std::chrono::duration<double, std::milli>;

realm_property_info_t property(const char* name, realm_property_type_e type, int flags = RLM_PROPERTY_NORMAL,
                               realm_collection_type_e collection = RLM_COLLECTION_TYPE_NONE, const char* target = "")
{
    return {name, "", type, collection, target, "", RLM_INVALID_PROPERTY_KEY, flags};
}

const realm_property_info_t PROPERTIES[] = {
    property("id", RLM_PROPERTY_TYPE_INT, RLM_PROPERTY_PRIMARY_KEY),
    property("num", RLM_PROPERTY_TYPE_INT),
    property("score", RLM_PROPERTY_TYPE_DOUBLE),
    property("name", RLM_PROPERTY_TYPE_STRING),
    property("tag", RLM_PROPERTY_TYPE_STRING, RLM_PROPERTY_INDEXED),
    property("mix", RLM_PROPERTY_TYPE_MIXED, RLM_PROPERTY_NULLABLE),
    property("list", RLM_PROPERTY_TYPE_INT, RLM_PROPERTY_NORMAL, RLM_COLLECTION_TYPE_LIST),
    property("link", RLM_PROPERTY_TYPE_OBJECT, RLM_PROPERTY_NULLABLE, RLM_COLLECTION_TYPE_NONE, "Item"),
};
enum { ID, NUM, SCORE, NAME, TAG, MIX, LIST, LINK, PROPERTY_COUNT };

class Bench {
public:
    Bench(const char* path, size_t objects, const char* filter)
        : m_filter(filter)
        , m_keys(objects)
    {
        const realm_class_info_t item{"Item", "id", PROPERTY_COUNT, 0, RLM_INVALID_CLASS_KEY, RLM_CLASS_NORMAL};
        const realm_property_info_t* properties[] = {PROPERTIES};
        auto schema = own(realm_schema_new(&item, 1, properties));
        auto config = make_config(path, RLM_SCHEMA_MODE_AUTOMATIC);
        realm_config_set_schema(config.get(), schema.get());
        realm_config_set_schema_version(config.get(), 1);
        m_realm = own(realm_open(config.get()));
        if (!m_realm)
            fail("open");
        bool found = false;
        realm_class_info_t info;
        check(realm_find_class(m_realm.get(), "Item", &found, &info), "find class");
        m_class = info.key;
        for (int i = 0; i < PROPERTY_COUNT; ++i) {
            realm_property_info_t p;
            check(realm_find_property(m_realm.get(), m_class, PROPERTIES[i].name, &found, &p) && found, "find property");
            m_columns[i] = p.key;
        }
        for (size_t i = 0; i < 1000; ++i)
            m_names.push_back("name of item " + std::to_string(i * 7919 % 1000));
    }

    void run()
    {
        create();
        read();
        count();
        find_all();
        aggregate();
        update();
        lists();
        time("100 small commits", 1, [&] {
            for (size_t i = 0; i < 100; ++i) {
                write([&] {
                    set(object(m_keys[i * 37 % size()]), NUM, integer(i));
                });
            }
        });
        time("delete half", 1, [&] {
            write([&] {
                for (size_t i = 0; i < size(); i += 2)
                    check(realm_object_delete(object(m_keys[i]).get()), "delete");
            });
        });
        // Both stacks must have the same results, and the compiler must not leave out any reads.
        std::fprintf(stderr, "sum of the results: %lld\n", static_cast<long long>(m_sum));
    }

private:
    const char* m_filter;
    std::vector<realm_object_key_t> m_keys;
    Ptr<realm_t> m_realm;
    realm_class_key_t m_class = 0;
    realm_property_key_t m_columns[PROPERTY_COUNT] = {};
    std::vector<std::string> m_names;
    int64_t m_sum = 0;

    size_t size() const
    {
        return m_keys.size();
    }

    void time(const char* name, int repetitions, const std::function<void()>& operation)
    {
        auto run_once = [&] {
            auto start = Clock::now();
            operation();
            return Milliseconds(Clock::now() - start).count();
        };
        if (m_filter && std::strstr(name, m_filter)) {
            for (double total = 0; total < 2000;)
                total += run_once();
            std::exit(0);
        }
        // Only the operations that change something matter for the ones after them.
        double best = run_once();
        for (int i = 1; i < repetitions && !m_filter; ++i)
            best = std::min(best, run_once());
        std::printf("%-34s %10.3f\n", name, best);
    }

    static realm_value_t integer(int64_t value)
    {
        realm_value_t v{};
        v.type = RLM_TYPE_INT;
        v.integer = value;
        return v;
    }

    static realm_value_t number(double value)
    {
        realm_value_t v{};
        v.type = RLM_TYPE_DOUBLE;
        v.dnum = value;
        return v;
    }

    realm_value_t name(size_t ndx) const
    {
        const std::string& text = m_names[ndx % m_names.size()];
        realm_value_t v{};
        v.type = RLM_TYPE_STRING;
        v.string = {text.data(), text.size()};
        return v;
    }

    /// The primary keys are in no order.
    static realm_value_t primary_key(size_t ndx)
    {
        return integer(ndx * 2654435761u % 100000007);
    }

    Ptr<realm_object_t> object(realm_object_key_t key) const
    {
        return own(realm_get_object(m_realm.get(), m_class, key));
    }

    void set(const Ptr<realm_object_t>& object, int property, realm_value_t value)
    {
        check(realm_set_value(object.get(), m_columns[property], value, false), "set");
    }

    template <class F>
    void write(F&& change)
    {
        check(realm_begin_write(m_realm.get()), "begin write");
        change();
        check(realm_commit(m_realm.get()), "commit");
    }

    void create()
    {
        time("insert objects", 1, [&] {
            check(realm_begin_write(m_realm.get()), "begin write");
            for (size_t i = 0; i < size(); ++i) {
                auto o = own(realm_object_create_with_primary_key(m_realm.get(), m_class, primary_key(i)));
                if (!o)
                    fail("create");
                const realm_value_t values[] = {integer(i * 31 % 10007), number(i * 0.5), name(i), name(i * 13),
                                                i % 2 ? integer(i) : name(i % 77)};
                check(realm_set_values(o.get(), 5, &m_columns[NUM], values, false), "set values");
                m_keys[i] = realm_object_get_key(o.get());
            }
        });
        time("commit", 1, [&] {
            check(realm_commit(m_realm.get()), "commit");
        });
    }

    void read()
    {
        time("read int by object key", 3, [&] {
            for (auto key : m_keys) {
                realm_value_t value;
                check(realm_get_value(object(key).get(), m_columns[NUM], &value), "get");
                m_sum += value.integer;
            }
        });
        time("read 5 properties", 3, [&] {
            for (auto key : m_keys) {
                realm_value_t values[5];
                check(realm_get_values(object(key).get(), 5, &m_columns[NUM], values), "get values");
                m_sum += values[0].integer;
            }
        });
        time("find by primary key", 3, [&] {
            for (size_t i = 0; i < size(); ++i) {
                bool found = false;
                auto o = own(realm_object_find_with_primary_key(m_realm.get(), m_class, primary_key(i), &found));
                m_sum += found;
            }
        });
    }

    Ptr<realm_query_t> query(const char* text)
    {
        auto q = own(realm_query_parse(m_realm.get(), m_class, text, 0, nullptr));
        if (!q)
            fail(text);
        return q;
    }

    void count_of(const char* text, int repetitions = 20)
    {
        time(("count " + std::string(text)).c_str(), repetitions, [&] {
            size_t matches = 0;
            check(realm_query_count(query(text).get(), &matches), text);
            m_sum += matches;
        });
    }

    void count()
    {
        count_of("num == 5000");
        count_of("num > 5000");
        count_of("num > 5000 && score < 1000");
        count_of("num BETWEEN {100, 200}");
        count_of("num IN {1, 5, 77, 900}");
        count_of("num + 1 > 5000");
        count_of("score > 100.5");
        count_of("mix == 77");
        count_of("name == 'name of item 7'");
        count_of("name CONTAINS 'item 77'");
        count_of("name BEGINSWITH[c] 'NAME'");
        count_of("tag == 'name of item 7'", 50); // has an index
    }

    /// Makes a list of results, and reads each.
    void find_all_of(const char* name, const char* text)
    {
        time(name, 3, [&] {
            auto results = own(realm_query_find_all(query(text).get()));
            size_t len = 0;
            check(realm_results_count(results.get(), &len), text);
            for (size_t i = 0; i < len; ++i) {
                realm_value_t value;
                check(realm_results_get(results.get(), i, &value), text);
                m_sum += value.link.target;
            }
        });
    }

    void find_all()
    {
        find_all_of("read all with num > 5000", "num > 5000");
        find_all_of("sort by num", "TRUEPREDICATE SORT(num ASC)");
        find_all_of("sort by name", "TRUEPREDICATE SORT(name ASC)");
        find_all_of("distinct name", "TRUEPREDICATE DISTINCT(name)");
    }

    void aggregate()
    {
        time("sum of num", 20, [&] {
            auto all = own(realm_object_find_all(m_realm.get(), m_class));
            realm_value_t value;
            bool found = false;
            check(realm_results_sum(all.get(), m_columns[NUM], &value, &found), "sum");
            m_sum += value.integer;
        });
        time("average of score", 20, [&] {
            auto all = own(realm_object_find_all(m_realm.get(), m_class));
            realm_value_t value;
            bool found = false;
            check(realm_results_average(all.get(), m_columns[SCORE], &value, &found), "average");
            m_sum += static_cast<int64_t>(value.dnum);
        });
    }

    void update()
    {
        time("update num of each object", 3, [&] {
            write([&] {
                for (size_t i = 0; i < size(); ++i)
                    set(object(m_keys[i]), NUM, integer(i % 5003));
            });
        });
        time("update text with an index", 3, [&] {
            write([&] {
                for (size_t i = 0; i < size() / 4; ++i)
                    set(object(m_keys[i]), TAG, name(i * 17 + 3));
            });
        });
        time("set links", 1, [&] {
            write([&] {
                for (size_t i = 0; i < size() / 2; ++i) {
                    realm_value_t link{};
                    link.type = RLM_TYPE_LINK;
                    link.link = {m_class, m_keys[i * 7 % size()]};
                    set(object(m_keys[i]), LINK, link);
                }
            });
        });
        count_of("link.num > 2000", 5);
    }

    void lists()
    {
        auto list = [&] {
            return own(realm_get_list(object(m_keys[0]).get(), m_columns[LIST]));
        };
        time("append to a list", 1, [&] {
            write([&] {
                auto l = list();
                for (size_t i = 0; i < size(); ++i)
                    check(realm_list_insert(l.get(), i, integer(i)), "insert");
            });
        });
        time("read a list", 3, [&] {
            auto l = list();
            for (size_t i = 0; i < size(); ++i) {
                realm_value_t value;
                check(realm_list_get(l.get(), i, &value), "get");
                m_sum += value.integer;
            }
        });
    }
};

} // namespace

int main(int argc, char** argv)
{
    if (argc < 3) {
        std::fprintf(stderr, "usage: %s <new.realm> <objects> [<part of a name>]\n", argv[0]);
        return 2;
    }
    std::remove(argv[1]);
    Bench(argv[1], std::strtoull(argv[2], nullptr, 10), argc > 3 ? argv[3] : nullptr).run();
}
