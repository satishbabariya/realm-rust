// Random operations that damage the memory or the file in C++, but not in the port. So only the port runs this, and
// the probe has its own simple copy of what must be in the realm. It knows only the public C API.
//
// There is an indexed list of strings, and some of the strings are too long for the index. A text has a full-text index, and
// the start of a word that is searched for can go on where a word in the index ends.
//
// First there are lists, dictionaries, links and plain values in properties of type mixed, while objects come and go.
// Then a migration makes the elements of sets and dictionaries optional. After that objects with links to them are
// deleted, which makes tombstones for a table with an unused column before the others.
//
//   repairs-hybrid run <seed> <operations> <new.realm>
//   repairs-hybrid dump <file.realm>

#include "probe.hpp"

#include <algorithm>
#include <map>
#include <sstream>

namespace {

using Text = std::string;

Text text_of(const realm_value_t& v)
{
    std::ostringstream out;
    switch (v.type) {
        case RLM_TYPE_NULL:
            return "null";
        case RLM_TYPE_INT:
            out << 'i' << v.integer;
            break;
        case RLM_TYPE_BOOL:
            out << 'b' << v.boolean;
            break;
        case RLM_TYPE_STRING:
            return "s" + Text(v.string.data, v.string.size);
        case RLM_TYPE_BINARY:
            return "x" + Text(reinterpret_cast<const char*>(v.binary.data), v.binary.size);
        case RLM_TYPE_TIMESTAMP:
            out << 't' << v.timestamp.seconds << '.' << v.timestamp.nanoseconds;
            break;
        case RLM_TYPE_FLOAT:
            out << 'f' << std::hexfloat << v.fnum;
            break;
        case RLM_TYPE_DOUBLE:
            out << 'd' << std::hexfloat << v.dnum;
            break;
        case RLM_TYPE_DECIMAL128:
            out << 'D' << v.decimal128.w[1] << ':' << v.decimal128.w[0];
            break;
        case RLM_TYPE_OBJECT_ID:
            return "o" + Text(reinterpret_cast<const char*>(v.object_id.bytes), 12);
        case RLM_TYPE_UUID:
            return "u" + Text(reinterpret_cast<const char*>(v.uuid.bytes), 16);
        case RLM_TYPE_LINK:
            out << 'L' << v.link.target_table << ':' << v.link.target;
            break;
        case RLM_TYPE_LIST:
        case RLM_TYPE_DICTIONARY:
            return "collection";
    }
    return out.str();
}

/// What a property of type mixed must have.
struct Content {
    enum { Plain, List, Dictionary } kind = Plain;
    Text plain = "null";
    std::vector<Text> list;
    std::map<Text, Text> dictionary;

    Text text() const
    {
        if (kind == Plain)
            return plain;
        Text out = kind == List ? "[" : "{";
        for (auto& e : list)
            out += e + ",";
        for (auto& [k, v] : dictionary)
            out += k + "=" + v + ",";
        return out + (kind == List ? "]" : "}");
    }
};

constexpr const char* MIXED[] = {"mixed1", "mixed2"};
constexpr size_t MIXED_COUNT = std::size(MIXED);

std::vector<Property> properties(bool nullable)
{
    std::vector<Property> props{{"_id", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_PRIMARY_KEY, ""},
                                {"first", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, nullable, ""}};
    for (auto& kind : KINDS) {
        if (kind.type == RLM_PROPERTY_TYPE_MIXED || kind.type == RLM_PROPERTY_TYPE_OBJECT)
            continue;
        props.push_back({Text("set_") + kind.name, kind.type, RLM_COLLECTION_TYPE_SET, nullable, ""});
        props.push_back({Text("dict_") + kind.name, kind.type, RLM_COLLECTION_TYPE_DICTIONARY, nullable, ""});
        props.push_back({Text("list_") + kind.name, kind.type, RLM_COLLECTION_TYPE_LIST, nullable, ""});
    }
    for (auto name : MIXED)
        props.push_back({name, RLM_PROPERTY_TYPE_MIXED, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, ""});
    props.push_back({"tags", RLM_PROPERTY_TYPE_STRING, RLM_COLLECTION_TYPE_LIST, nullable | RLM_PROPERTY_INDEXED, ""});
    props.push_back({"words", RLM_PROPERTY_TYPE_STRING, RLM_COLLECTION_TYPE_NONE,
                     RLM_PROPERTY_NULLABLE | RLM_PROPERTY_FULLTEXT_INDEXED, ""});
    props.push_back({"link", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, "C"});
    return props;
}

class Repairs {
public:
    Repairs(uint64_t seed, const char* path)
        : m_random{seed}
        , m_values(m_random)
        , m_path(path)
    {
    }

    void run(size_t operations)
    {
        open(false);
        write(operations / 2);
        close();
        open(true);
        compare();
        write(operations - operations / 2);
        close();
        open(true);
        compare();
        close();
        std::printf("objects %zu created %" PRId64 "\n", m_objects.size(), m_next_id);
    }

private:
    struct Object {
        int64_t id;
        Content mixed[MIXED_COUNT];
        /// By the name of the property. The elements of a set are in the order that realm gives them.
        std::map<Text, std::vector<Text>> collections;
        realm_object_key_t link = -1;
        std::vector<Text> words;
    };

    Random m_random;
    Values m_values;
    const char* m_path;
    Ptr<realm_t> m_realm;
    realm_class_key_t m_class = 0;
    std::vector<realm_property_info_t> m_props;
    std::map<realm_object_key_t, Object> m_objects;
    int64_t m_next_id = 0;

    void open(bool nullable)
    {
        auto config = make_config(m_path, RLM_SCHEMA_MODE_AUTOMATIC);
        auto schema = make_schema(properties(nullable));
        realm_config_set_schema(config.get(), schema.get());
        realm_config_set_schema_version(config.get(), nullable);
        m_realm = own(realm_open(config.get()));
        check(bool(m_realm), "realm_open");
        realm_class_info_t info;
        bool found = false;
        check(realm_find_class(m_realm.get(), "C", &found, &info) && found, "realm_find_class");
        m_class = info.key;
        m_props.resize(info.num_properties);
        size_t n = 0;
        check(realm_get_class_properties(m_realm.get(), m_class, m_props.data(), m_props.size(), &n), "properties");
    }

    void close()
    {
        check(realm_close(m_realm.get()), "realm_close");
        m_realm.reset();
    }

    realm_property_key_t column(const Text& name)
    {
        for (auto& p : m_props) {
            if (name == p.name)
                return p.key;
        }
        fail(name.c_str());
    }

    Ptr<realm_object_t> object(realm_object_key_t key)
    {
        auto obj = own(realm_get_object(m_realm.get(), m_class, key));
        check(bool(obj), "realm_get_object");
        return obj;
    }

    std::map<realm_object_key_t, Object>::iterator any_object()
    {
        return std::next(m_objects.begin(), ptrdiff_t(m_random.below(m_objects.size())));
    }

    realm_value_t link_to(realm_object_key_t key)
    {
        realm_value_t v{};
        v.type = RLM_TYPE_LINK;
        v.link = {m_class, key};
        return v;
    }

    realm_value_t plain_value()
    {
        m_values.links = {link_to(any_object()->first)};
        return one_form(m_values.get(RLM_PROPERTY_TYPE_MIXED));
    }

    /// Values can be equal but not the same, such as 0 and -0. Realm then keeps the one that is there. So this gives
    /// only one form of each.
    realm_value_t one_form(realm_value_t v)
    {
        if (v.type == RLM_TYPE_FLOAT && !(v.fnum > 0))
            v.fnum = -1.5f;
        else if (v.type == RLM_TYPE_DOUBLE && !(v.dnum > 0))
            v.dnum = -2.5;
        else if (v.type == RLM_TYPE_DECIMAL128)
            v.decimal128 = {{1 + m_random.below(9), 0x3040000000000000}};
        return v;
    }

    void create()
    {
        auto obj = own(realm_object_create_with_primary_key(m_realm.get(), m_class, m_values.of(m_next_id)));
        check(bool(obj), "create");
        auto key = realm_object_get_key(obj.get());
        auto& expected = m_objects[key];
        expected.id = m_next_id++;
        for (auto& p : m_props) {
            if (p.collection_type == RLM_COLLECTION_TYPE_NONE || m_random.one_in(2))
                continue;
            fill(obj.get(), p, expected.collections[p.name]);
        }
    }

    void fill(realm_object_t* obj, const realm_property_info_t& p, std::vector<Text>& expected)
    {
        for (size_t n = m_random.below(8); n > 0; --n) {
            auto v = one_form(m_values.get(p.type));
            if (p.collection_type == RLM_COLLECTION_TYPE_LIST) {
                auto list = own(realm_get_list(obj, p.key));
                if ((p.flags & RLM_PROPERTY_INDEXED) && std::count(expected.begin(), expected.end(), text_of(v)) != 0)
                    continue;
                if (accepted(p, v, realm_list_insert(list.get(), expected.size(), v)))
                    expected.push_back(text_of(v));
            }
            else if (p.collection_type == RLM_COLLECTION_TYPE_SET) {
                auto set = own(realm_get_set(obj, p.key));
                size_t at = 0;
                bool inserted = false;
                check(realm_set_insert(set.get(), v, &at, &inserted), "realm_set_insert");
                if (inserted)
                    expected.insert(expected.begin() + ptrdiff_t(at), text_of(v));
            }
            else {
                auto dict = own(realm_get_dictionary(obj, p.key));
                Text name = "key" + std::to_string(n);
                size_t at = 0;
                check(realm_dictionary_insert(dict.get(), m_values.of(name), v, &at, nullptr), "realm_dictionary_insert");
                expected.insert(expected.begin() + ptrdiff_t(at), name + "=" + text_of(v));
            }
        }
    }

    /// A list never has a string twice, because realm-core adds an object to the index again if it is the last one with
    /// the string, and later removes only one of the two. The strings are short because a search in realm-core also
    /// gives an object with another string that starts with the same 4 bytes, if it is the only one.
    const std::vector<Text> m_tags{"a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"};

    /// Checks the result of a change of a list. An index cannot have a string with more than 200 bytes.
    bool accepted(const realm_property_info_t& p, const realm_value_t& v, bool result)
    {
        bool expected = !(p.flags & RLM_PROPERTY_INDEXED) || v.type != RLM_TYPE_STRING || v.string.size <= 200;
        if (result != expected)
            fail(p.name);
        realm_clear_last_error();
        return result;
    }

    void change_tags()
    {
        auto at = any_object();
        auto col = column("tags");
        auto& p = *std::find_if(m_props.begin(), m_props.end(), [&](auto& p) { return p.key == col; });
        auto list = own(realm_get_list(object(at->first).get(), col));
        check(bool(list), "realm_get_list");
        auto& tags = at->second.collections["tags"];
        size_t ndx = m_random.below(tags.size() + 1);
        auto place = tags.begin() + ptrdiff_t(ndx);
        auto v = m_random.one_in(3) ? m_values.get(p.type) : m_values.of(m_tags[m_random.below(m_tags.size())]);
        if (std::count(tags.begin(), tags.end(), text_of(v)) != 0)
            return;
        if (place == tags.end() || m_random.one_in(3)) {
            if (accepted(p, v, realm_list_insert(list.get(), ndx, v)))
                tags.insert(place, text_of(v));
        }
        else if (m_random.one_in(2)) {
            if (accepted(p, v, realm_list_set(list.get(), ndx, v)))
                *place = text_of(v);
        }
        else if (m_random.one_in(8)) {
            check(realm_list_clear(list.get()), "realm_list_clear");
            tags.clear();
        }
        else {
            check(realm_list_erase(list.get(), ndx), "realm_list_erase");
            tags.erase(place);
        }
    }

    void erase()
    {
        auto at = any_object();
        check(realm_object_delete(object(at->first).get()), "realm_object_delete");
        Text link = text_of(link_to(at->first));
        for (auto& [key, other] : m_objects) {
            if (other.link == at->first)
                other.link = -1;
            for (auto& mixed : other.mixed) {
                if (mixed.plain == link)
                    mixed.plain = "null";
            }
        }
        m_objects.erase(at);
    }

    void set_mixed()
    {
        auto at = any_object();
        size_t which = m_random.below(MIXED_COUNT);
        auto col = column(MIXED[which]);
        auto obj = object(at->first);
        auto& expected = at->second.mixed[which];
        switch (m_random.below(4)) {
            case 0:
            case 1: {
                auto v = plain_value();
                check(realm_set_value(obj.get(), col, v, false), "realm_set_value");
                expected = {};
                expected.plain = text_of(v);
                break;
            }
            case 2:
                check(bool(own(realm_set_list(obj.get(), col))), "realm_set_list");
                if (expected.kind != Content::List)
                    expected = {};
                expected.kind = Content::List;
                expected.plain = "";
                break;
            default:
                check(bool(own(realm_set_dictionary(obj.get(), col))), "realm_set_dictionary");
                if (expected.kind != Content::Dictionary)
                    expected = {};
                expected.kind = Content::Dictionary;
                expected.plain = "";
        }
    }

    void change_collection()
    {
        auto at = any_object();
        size_t which = m_random.below(MIXED_COUNT);
        auto col = column(MIXED[which]);
        auto obj = object(at->first);
        auto& expected = at->second.mixed[which];
        // No links, because `erase` does not look for them in here.
        auto v = m_values.get(KINDS[m_random.below(4)].type);
        if (expected.kind == Content::List) {
            auto list = own(realm_get_list(obj.get(), col));
            check(bool(list), "realm_get_list");
            auto& l = expected.list;
            if (!l.empty() && m_random.one_in(3)) {
                size_t ndx = m_random.below(l.size());
                check(realm_list_erase(list.get(), ndx), "realm_list_erase");
                l.erase(l.begin() + ptrdiff_t(ndx));
            }
            else {
                size_t ndx = m_random.below(l.size() + 1);
                check(realm_list_insert(list.get(), ndx, v), "realm_list_insert");
                l.insert(l.begin() + ptrdiff_t(ndx), text_of(v));
            }
        }
        else if (expected.kind == Content::Dictionary) {
            auto dict = own(realm_get_dictionary(obj.get(), col));
            check(bool(dict), "realm_get_dictionary");
            // A clear through one handle, and then an insertion through another that has seen the old content.
            auto other = own(realm_get_dictionary(obj.get(), col));
            size_t size = 0;
            check(realm_dictionary_size(other.get(), &size) && size == expected.dictionary.size(), "size before a clear");
            if (m_random.one_in(4)) {
                check(realm_dictionary_clear(dict.get()), "realm_dictionary_clear");
                expected.dictionary.clear();
                std::swap(dict, other);
            }
            Text name = "key" + std::to_string(m_random.below(8));
            check(realm_dictionary_insert(dict.get(), m_values.of(name), v, nullptr, nullptr), "realm_dictionary_insert");
            expected.dictionary[name] = text_of(v);
            check(realm_dictionary_size(other.get(), &size) && size == expected.dictionary.size(), "size after a change");
        }
    }

    void set_link()
    {
        auto at = any_object();
        auto target = any_object()->first;
        check(realm_set_value(object(at->first).get(), column("link"), link_to(target), false), "realm_set_value");
        at->second.link = target;
    }

    /// The index has a level for each 4 bytes of a word.
    const std::vector<Text> m_words{"hel", "help", "helpe", "helped", "helper", "helperha", "helperhand", "help1234", "hold"};

    void set_words()
    {
        auto at = any_object();
        auto& words = at->second.words;
        words.clear();
        Text text;
        for (size_t n = m_random.below(4); n > 0; --n) {
            words.push_back(m_words[m_random.below(m_words.size())]);
            text += words.back() + " ";
        }
        check(realm_set_value(object(at->first).get(), column("words"), m_values.of(text), false), "realm_set_value");
    }

    /// The number of objects with a word that starts with a text, which the full-text index gives. There is no search for whole
    /// words, because realm-core also gives the objects with a shorter word if that ends with a level and the rest is the same.
    void compare_words()
    {
        for (auto& searched : m_words) {
            auto text = "words TEXT '" + searched + "*'";
            auto query = own(realm_query_parse(m_realm.get(), m_class, text.c_str(), 0, nullptr));
            size_t count = 0;
            check(query && realm_query_count(query.get(), &count), "realm_query_count");
            auto matches = [&](auto& word) {
                return word.compare(0, searched.size(), searched) == 0;
            };
            auto has_word = [&](auto& e) {
                return std::any_of(e.second.words.begin(), e.second.words.end(), matches);
            };
            check(count == size_t(std::count_if(m_objects.begin(), m_objects.end(), has_word)), text.c_str());
        }
    }

    void write(size_t operations)
    {
        while (operations > 0) {
            check(realm_begin_write(m_realm.get()), "realm_begin_write");
            for (size_t n = 1 + m_random.below(60); n > 0 && operations > 0; --n, --operations) {
                size_t what = m_random.below(17);
                if (m_objects.empty() || what < 3)
                    create();
                else if (what < 5)
                    erase();
                else if (what < 8)
                    set_mixed();
                else if (what < 11)
                    change_collection();
                else if (what < 14)
                    change_tags();
                else if (what < 16)
                    set_words();
                else
                    set_link();
            }
            compare();
            check(realm_commit(m_realm.get()), "realm_commit");
        }
    }

    Text actual_mixed(realm_object_t* obj, realm_property_key_t col)
    {
        realm_value_t v{};
        check(realm_get_value(obj, col, &v), "realm_get_value");
        Content out;
        size_t size = 0;
        if (v.type == RLM_TYPE_LIST) {
            out.kind = Content::List;
            auto list = own(realm_get_list(obj, col));
            check(realm_list_size(list.get(), &size), "realm_list_size");
            for (size_t i = 0; i < size; ++i) {
                check(realm_list_get(list.get(), i, &v), "realm_list_get");
                out.list.push_back(text_of(v));
            }
        }
        else if (v.type == RLM_TYPE_DICTIONARY) {
            out.kind = Content::Dictionary;
            auto dict = own(realm_get_dictionary(obj, col));
            check(realm_dictionary_size(dict.get(), &size), "realm_dictionary_size");
            for (size_t i = 0; i < size; ++i) {
                realm_value_t k{};
                check(realm_dictionary_get(dict.get(), i, &k, &v), "realm_dictionary_get");
                Text name(k.string.data, k.string.size);
                out.dictionary[name] = text_of(v);
            }
        }
        else {
            out.plain = text_of(v);
        }
        return out.text();
    }

    std::vector<Text> actual_collection(realm_object_t* obj, const realm_property_info_t& p)
    {
        std::vector<Text> out;
        realm_value_t k{}, v{};
        size_t size = 0;
        if (p.collection_type == RLM_COLLECTION_TYPE_LIST) {
            auto list = own(realm_get_list(obj, p.key));
            check(realm_list_size(list.get(), &size), "realm_list_size");
            for (size_t i = 0; i < size; ++i) {
                check(realm_list_get(list.get(), i, &v), "realm_list_get");
                out.push_back(text_of(v));
            }
        }
        else if (p.collection_type == RLM_COLLECTION_TYPE_SET) {
            auto set = own(realm_get_set(obj, p.key));
            check(realm_set_size(set.get(), &size), "realm_set_size");
            for (size_t i = 0; i < size; ++i) {
                check(realm_set_get(set.get(), i, &v), "realm_set_get");
                out.push_back(text_of(v));
            }
        }
        else {
            auto dict = own(realm_get_dictionary(obj, p.key));
            check(realm_dictionary_size(dict.get(), &size), "realm_dictionary_size");
            for (size_t i = 0; i < size; ++i) {
                check(realm_dictionary_get(dict.get(), i, &k, &v), "realm_dictionary_get");
                Text name(k.string.data, k.string.size);
                out.push_back(name + "=" + text_of(v));
            }
        }
        return out;
    }

    void same(const Text& expected, const Text& actual, int64_t id, const char* name)
    {
        if (expected != actual) {
            std::fprintf(stderr, "object %" PRId64 " property %s: \"%s\", not \"%s\"\n", id, name, actual.c_str(),
                         expected.c_str());
            std::exit(1);
        }
    }

    /// The number of objects with a tag, which the index gives, must be that in the copy.
    void compare_index()
    {
        for (auto& tag : m_tags) {
            auto v = m_values.of(tag);
            realm_query_arg_t arg{1, false, &v};
            auto query = own(realm_query_parse(m_realm.get(), m_class, "ANY tags == $0", 1, &arg));
            size_t count = 0;
            check(query && realm_query_count(query.get(), &count), "realm_query_count");
            auto has_tag = [&](auto& e) {
                auto tags = e.second.collections.find("tags");
                return tags != e.second.collections.end() &&
                       std::count(tags->second.begin(), tags->second.end(), "s" + tag) != 0;
            };
            check(count == size_t(std::count_if(m_objects.begin(), m_objects.end(), has_tag)), "count of a tag");
        }
    }

    /// Compares all that is in the realm with the copy.
    void compare()
    {
        compare_index();
        compare_words();
        size_t count = 0;
        check(realm_get_num_objects(m_realm.get(), m_class, &count) && count == m_objects.size(), "number of objects");
        for (auto& [key, expected] : m_objects) {
            auto obj = object(key);
            realm_value_t v{};
            check(realm_get_value(obj.get(), column("_id"), &v) && v.integer == expected.id, "_id");
            check(realm_get_value(obj.get(), column("link"), &v), "link");
            same(expected.link == -1 ? "null" : text_of(link_to(expected.link)), text_of(v), expected.id, "link");
            for (size_t i = 0; i < MIXED_COUNT; ++i)
                same(expected.mixed[i].text(), actual_mixed(obj.get(), column(MIXED[i])), expected.id, MIXED[i]);
            for (auto& p : m_props) {
                if (p.collection_type == RLM_COLLECTION_TYPE_NONE)
                    continue;
                Text texts[2];
                for (auto& e : expected.collections[p.name])
                    texts[0] += e + ",";
                for (auto& e : actual_collection(obj.get(), p))
                    texts[1] += e + ",";
                same(texts[0], texts[1], expected.id, p.name);
            }
        }
    }
};

int run(uint64_t seed, size_t operations, const char* path)
{
    std::remove(path);
    Repairs(seed, path).run(operations);
    return 0;
}

} // namespace

int main(int argc, char** argv)
{
    return probe_main(argc, argv, run);
}
