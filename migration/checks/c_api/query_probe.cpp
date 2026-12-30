// Drives queries through the public C API only: random query strings over random objects.
//
//   query_probe run <seed> <operations> <new.realm>   random writes and queries, prints the outcome of each
//   query_probe dump <file.realm>                     prints the whole content of a file
//
// Built twice, against the oracle and against the hybrid, like collections_probe. For one seed both must print the
// same and write the same file, and each must read the file of the other. A seed picks which columns have a search
// index, so the same query runs with and without one.
//
// Each query prints its description, its count, its first object, the objects it finds, and the aggregates of a
// column over them; then the results are sorted, made distinct, limited and filtered again through the API. Every
// 100 operations, each object must be found by the value of each column that has a search index.
//
// Fixed queries run once per seed: about 150 over `Q`, and over class `G` geoWithin with circles, boxes and polygons
// (also invalid rings and holes), public names of properties, and strings that do not parse.
//
// Left out, because the C++ code crashes or uses freed memory there (see the JOURNAL, "A random query probe"):
//   a link compared with an indexed property of any type: the search index asserts;
//   LIMIT(0) and then a sort or distinct: the sorter reads an empty list of columns;
//   ==[c] and !=[c] on an indexed property of any type: the C++ code reads a leaf that it has not set up;
//   a predicate of `Q` appended to a query of `T`: the parser takes `@links.T.qs` there, and the description crashes;
//   an integer literal in the list after IN for a column of floats or doubles: it matches every object;
//   IN inside of an OR, for most types: the C++ code leaves the query of the OR broken, and crashes in the next Or();
//   a float, double or decimal in an indexed property of any type: setting 1.5 as a double where it is 1.5 as a float
//   leaves the search index with the float, so it no longer finds the object, and erasing it reads past the end;
//   a null bound of BETWEEN: the C++ code reads it as a number or a timestamp from memory that is not set;
//   >= the smallest or <= the largest integer: it parses to TRUEPREDICATE, which crashes as the first operand of an OR;
//   an empty string for `$K0`: the C++ code reads the last element of an empty path.

#include "probe.hpp"
#include <cstring>

#include <map>

namespace {

// ---- Schema ----

struct Column {
    const char* name;
    realm_property_type_e type;
    realm_collection_type_e collection;
    int flags;
    const char* target;
};

/// The columns of class `Q`. The ones that can have a search index come first, up to `INDEXABLE`.
const Column Q_COLUMNS[] = {
    {"i", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, 0, ""},
    {"i_n", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, ""},
    {"b", RLM_PROPERTY_TYPE_BOOL, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, ""},
    {"s", RLM_PROPERTY_TYPE_STRING, RLM_COLLECTION_TYPE_NONE, 0, ""},
    {"s_n", RLM_PROPERTY_TYPE_STRING, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, ""},
    {"ts", RLM_PROPERTY_TYPE_TIMESTAMP, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, ""},
    {"oid", RLM_PROPERTY_TYPE_OBJECT_ID, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, ""},
    {"uuid", RLM_PROPERTY_TYPE_UUID, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, ""},
    {"mixed", RLM_PROPERTY_TYPE_MIXED, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, ""},
    {"d", RLM_PROPERTY_TYPE_DOUBLE, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, ""},
    {"f", RLM_PROPERTY_TYPE_FLOAT, RLM_COLLECTION_TYPE_NONE, 0, ""},
    {"dec", RLM_PROPERTY_TYPE_DECIMAL128, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, ""},
    {"bin", RLM_PROPERTY_TYPE_BINARY, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, ""},
    {"link", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, "Q"},
    {"links", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_LIST, 0, "Q"},
    {"lset", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_SET, 0, "Q"},
    {"li", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_LIST, 0, ""},
    {"ld", RLM_PROPERTY_TYPE_DOUBLE, RLM_COLLECTION_TYPE_LIST, RLM_PROPERTY_NULLABLE, ""},
    {"ls", RLM_PROPERTY_TYPE_STRING, RLM_COLLECTION_TYPE_LIST, 0, ""},
    {"lm", RLM_PROPERTY_TYPE_MIXED, RLM_COLLECTION_TYPE_LIST, RLM_PROPERTY_NULLABLE, ""},
    {"si", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_SET, 0, ""},
    {"ss", RLM_PROPERTY_TYPE_STRING, RLM_COLLECTION_TYPE_SET, 0, ""},
    {"dii", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_DICTIONARY, RLM_PROPERTY_NULLABLE, ""},
    {"dm", RLM_PROPERTY_TYPE_MIXED, RLM_COLLECTION_TYPE_DICTIONARY, RLM_PROPERTY_NULLABLE, ""},
};
constexpr size_t INDEXABLE = 9;

/// The columns of class `T`, which links to `Q`, so that `Q` has backlinks.
const Column T_COLUMNS[] = {
    {"v", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, 0, ""},
    {"text", RLM_PROPERTY_TYPE_STRING, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, ""},
    {"q", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, "Q"},
    {"qs", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_LIST, 0, "Q"},
};

struct Schema {
    std::vector<realm_property_info_t> q, t, g, loc;
    Ptr<realm_schema_t> schema;

    /// `indexed`: a bit for each of the first `INDEXABLE` columns of `Q`. `fulltext`: `T.text` has a full-text index.
    Schema(unsigned indexed, bool fulltext)
    {
        auto info = [](const char* name, realm_property_type_e type, realm_collection_type_e collection,
                       const char* target, int flags) {
            return realm_property_info_t{name, "", type, collection, target, "", 0, flags};
        };
        q.push_back(info("_id", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, "", RLM_PROPERTY_PRIMARY_KEY));
        for (size_t i = 0; i < std::size(Q_COLUMNS); ++i) {
            auto& c = Q_COLUMNS[i];
            int flags = c.flags | (i < INDEXABLE && (indexed >> i) & 1 ? RLM_PROPERTY_INDEXED : 0);
            q.push_back(info(c.name, c.type, c.collection, c.target, flags));
        }
        t.push_back(info("_id", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, "", RLM_PROPERTY_PRIMARY_KEY));
        for (auto& c : T_COLUMNS) {
            int flags = c.flags | (fulltext && std::strcmp(c.name, "text") == 0 ? RLM_PROPERTY_FULLTEXT_INDEXED : 0);
            t.push_back(info(c.name, c.type, c.collection, c.target, flags));
        }
        // `G` and its embedded `Loc` are only for the fixed geospatial queries. Two properties of `G` have public
        // names, which the queries use.
        g.push_back(info("_id", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, "", RLM_PROPERTY_PRIMARY_KEY));
        g.push_back(realm_property_info_t{"n", "num", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, "", "", 0, 0});
        g.push_back(realm_property_info_t{"loc", "where", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_NONE, "Loc",
                                          "", 0, RLM_PROPERTY_NULLABLE});
        loc.push_back(info("type", RLM_PROPERTY_TYPE_STRING, RLM_COLLECTION_TYPE_NONE, "", 0));
        loc.push_back(info("coordinates", RLM_PROPERTY_TYPE_DOUBLE, RLM_COLLECTION_TYPE_LIST, "", 0));
        const realm_class_info_t classes[] = {{"Q", "_id", q.size(), 0, 0, RLM_CLASS_NORMAL},
                                              {"T", "_id", t.size(), 0, 0, RLM_CLASS_NORMAL},
                                              {"G", "_id", g.size(), 0, 0, RLM_CLASS_NORMAL},
                                              {"Loc", "", loc.size(), 0, 0, RLM_CLASS_EMBEDDED}};
        const realm_property_info_t* lists[] = {q.data(), t.data(), g.data(), loc.data()};
        schema = own(realm_schema_new(classes, 4, lists));
        check(bool(schema), "realm_schema_new");
    }
};

// ---- Query strings ----

/// A query string and its arguments. The values of string and binary arguments point into `Values`.
struct Text {
    std::string s;
    std::vector<realm_value_t> scalars;
    /// Each argument is a value or a list of values.
    std::vector<std::vector<realm_value_t>> args;
    std::vector<bool> is_list;

    std::string arg(realm_value_t v)
    {
        args.push_back({v});
        is_list.push_back(false);
        return "$" + std::to_string(args.size() - 1);
    }
    std::string list_arg(std::vector<realm_value_t> v)
    {
        args.push_back(std::move(v));
        is_list.push_back(true);
        return "$" + std::to_string(args.size() - 1);
    }
    std::vector<realm_query_arg_t> c_args()
    {
        std::vector<realm_query_arg_t> out;
        for (size_t i = 0; i < args.size(); ++i)
            out.push_back({args[i].size(), bool(is_list[i]), args[i].data()});
        return out;
    }
};

const char* const NUMERIC_OPS[] = {"==", "!=", "<", "<=", ">", ">="};
const char* const STRING_OPS[] = {"==", "!=", "BEGINSWITH", "ENDSWITH", "CONTAINS", "LIKE", "==[c]", "!=[c]",
                                  "BEGINSWITH[c]", "ENDSWITH[c]", "CONTAINS[c]", "LIKE[c]"};
const char* const STRING_LITERALS[] = {"'a'", "'B'", "''", "\"abc\"", "'z'", "'*a*'", "'?'", "'a?c*'", "'\\u00e9'",
                                       "'aa'", "'Bb'", "'k1'"};
const char* const INT_LITERALS[] = {"0", "1", "-1", "3", "42", "127", "-128", "65536", "2147483648", "0x10", "5"};
const char* const DOUBLE_LITERALS[] = {"0.0", "1.5", "-2.25", "3.0", "1e30", "-0.0", "inf", "-inf", "0.1"};
const char* const TYPE_NAMES[] = {"'int'", "'string'", "'double'", "'bool'", "'null'", "'binary'", "'timestamp'",
                                  "'float'", "'decimal'", "'objectid'", "'uuid'", "'object'", "'numeric'"};
const char* const AGGREGATES[] = {"@count", "@size", "@sum", "@min", "@max", "@avg"};

struct Generator {
    Random& random;
    Values& values;
    /// The `_id`s of objects of `Q` that exist, for literals and link arguments.
    const std::vector<int64_t>& ids;
    /// If `Q.mixed` has a search index. The C++ code asserts when it looks up a link there.
    bool mixed_indexed = false;

    const char* pick(const char* const* list, size_t n)
    {
        return list[random.below(n)];
    }
    template <size_t N>
    const char* pick(const char* const (&list)[N])
    {
        return pick(list, N);
    }

    /// A value to compare with a column of `type`: a literal or an argument.
    /// `bound`: a bound of BETWEEN, which is never null. The C++ code reads a null bound as a number or a timestamp
    /// from memory that the null value does not set.
    /// `in_list`: an element of a list after IN. The C++ code reads an integer literal there as something else for a
    /// column of floats or doubles: it finds every object, and crashes when that is the first operand of an OR.
    std::string value(Text& t, realm_property_type_e type, bool bound = false, bool in_list = false)
    {
        if (!bound && random.one_in(12))
            return random.one_in(2) ? "NULL" : "nil";
        if (random.one_in(3)) {
            switch (type) {
                case RLM_PROPERTY_TYPE_INT:
                    return pick(INT_LITERALS);
                case RLM_PROPERTY_TYPE_DOUBLE:
                case RLM_PROPERTY_TYPE_FLOAT:
                case RLM_PROPERTY_TYPE_DECIMAL128:
                    return random.one_in(3) && !(in_list && type != RLM_PROPERTY_TYPE_DECIMAL128) ? pick(INT_LITERALS)
                                                                                                 : pick(DOUBLE_LITERALS);
                case RLM_PROPERTY_TYPE_STRING:
                    return pick(STRING_LITERALS);
                case RLM_PROPERTY_TYPE_BOOL:
                    return random.one_in(2) ? "true" : "FALSE";
                case RLM_PROPERTY_TYPE_TIMESTAMP:
                    return random.one_in(2) ? "T0:0" : "T15:499999999";
                case RLM_PROPERTY_TYPE_OBJECT_ID:
                    return "oid(000000000000000000000001)";
                case RLM_PROPERTY_TYPE_UUID:
                    return "uuid(00000000-0000-0000-0000-000000000001)";
                case RLM_PROPERTY_TYPE_BINARY:
                    return random.one_in(2) ? "B64\"YWI=\"" : "'a'";
                case RLM_PROPERTY_TYPE_OBJECT:
                    return ids.empty() ? "NULL" : "O#" + std::to_string(random.below(ids.size())) + ";";
                default:
                    return random.one_in(2) ? pick(INT_LITERALS) : pick(STRING_LITERALS);
            }
        }
        // Rarely a value of another type.
        realm_property_type_e of = !bound && random.one_in(20) ? RLM_PROPERTY_TYPE_MIXED : type;
        if (of == RLM_PROPERTY_TYPE_OBJECT && values.links.empty())
            return "NULL";
        realm_value_t v = values.get(of);
        while (v.type == RLM_TYPE_LINK && type != RLM_PROPERTY_TYPE_OBJECT && mixed_indexed)
            v = values.get(of);
        return t.arg(v);
    }

    std::string list_value(Text& t, realm_property_type_e type)
    {
        size_t n = random.below(4);
        if (random.one_in(2)) {
            std::vector<realm_value_t> list;
            for (size_t i = 0; i < n; ++i)
                list.push_back(type == RLM_PROPERTY_TYPE_OBJECT && values.links.empty() ? values.null() : values.get(type));
            return t.list_arg(std::move(list));
        }
        std::string s = "{";
        for (size_t i = 0; i < n; ++i)
            s += (i ? ", " : "") + value(t, type, false, true);
        return s + "}";
    }

    /// A column of `Q`, and its type.
    const Column& column(bool scalar_only)
    {
        size_t n = scalar_only ? 14 : std::size(Q_COLUMNS);
        return Q_COLUMNS[random.below(n)];
    }

    std::string compare(Text& t, const std::string& path, realm_property_type_e type)
    {
        switch (type) {
            case RLM_PROPERTY_TYPE_STRING:
            case RLM_PROPERTY_TYPE_BINARY:
                return path + " " + pick(STRING_OPS) + " " + value(t, type);
            case RLM_PROPERTY_TYPE_BOOL:
            case RLM_PROPERTY_TYPE_OBJECT_ID:
            case RLM_PROPERTY_TYPE_UUID:
            case RLM_PROPERTY_TYPE_OBJECT:
                return path + (random.one_in(2) ? " == " : " != ") + value(t, type);
            case RLM_PROPERTY_TYPE_MIXED:
                if (random.one_in(3)) {
                    std::string op = pick(STRING_OPS);
                    // The C++ code reads a leaf it has not set up for ==[c] on an indexed property of any type.
                    if (path == "mixed" && mixed_indexed && (op == "==[c]" || op == "!=[c]"))
                        op.resize(2);
                    return path + " " + op + " " + value(t, RLM_PROPERTY_TYPE_STRING);
                }
                return numeric(t, path, RLM_PROPERTY_TYPE_MIXED);
            default:
                return numeric(t, path, type);
        }
    }

    /// `>= the smallest integer` and `<= the largest` are always true, and parse to TRUEPREDICATE. The C++ code
    /// crashes when that is the first operand of an OR, so those become `>` and `<`.
    std::string numeric(Text& t, const std::string& path, realm_property_type_e type)
    {
        std::string op = pick(NUMERIC_OPS);
        std::string v = value(t, type);
        if (v[0] == '$') {
            const auto& a = t.args[std::stoul(v.substr(1))][0];
            if (a.type == RLM_TYPE_INT &&
                ((op == ">=" && a.integer == INT64_MIN) || (op == "<=" && a.integer == INT64_MAX)))
                op.resize(1);
        }
        return path + " " + op + " " + v;
    }

    std::string predicate(Text& t, int depth)
    {
        switch (depth > 0 ? random.below(24) : 2 + random.below(19)) {
            case 0:
                return "(" + predicate(t, depth - 1) + (random.one_in(2) ? " AND " : " && ") + predicate(t, depth - 1) + ")";
            case 1: {
                std::string a = predicate(t, depth - 1), b = predicate(t, depth - 1);
                // An IN inside of an OR leaves the query of the OR broken: the C++ code crashes in the next Or().
                bool in = (a + b).find(" IN ") != std::string::npos;
                return "(" + a + (in ? " AND " : random.one_in(2) ? " OR " : " || ") + b + ")";
            }
            case 2:
            case 3:
            case 4:
            case 5: {
                auto& c = column(true);
                return compare(t, c.name, c.type);
            }
            case 6: {
                // A column of a linked object, through one or two links.
                auto& c = column(true);
                std::string path = random.one_in(3) ? "link.link." : random.one_in(2) ? "link." : "links.";
                if (random.one_in(4))
                    path = std::string(random.one_in(2) ? "ANY " : random.one_in(2) ? "ALL " : "NONE ") + "links.";
                return compare(t, path + c.name, c.type);
            }
            case 7: {
                static const char* const lists[] = {"li", "ld", "ls", "lm", "si", "ss"};
                static const realm_property_type_e types[] = {RLM_PROPERTY_TYPE_INT, RLM_PROPERTY_TYPE_DOUBLE,
                                                              RLM_PROPERTY_TYPE_STRING, RLM_PROPERTY_TYPE_MIXED,
                                                              RLM_PROPERTY_TYPE_INT, RLM_PROPERTY_TYPE_STRING};
                size_t k = random.below(std::size(lists));
                std::string quantifier = random.one_in(2) ? "" : random.one_in(3) ? "ALL " : random.one_in(2) ? "NONE " : "ANY ";
                return compare(t, quantifier + lists[k], types[k]);
            }
            case 8: {
                // An aggregate of a list, a set, a dictionary or the links.
                static const char* const collections[] = {"li", "ld", "ls", "lm", "si", "ss", "dii", "dm", "links"};
                std::string path = std::string(collections[random.below(std::size(collections))]) + "." + pick(AGGREGATES);
                if (path.rfind("links.@", 0) == 0 && path != "links.@count" && path != "links.@size")
                    path = "links.@" + std::string(random.one_in(2) ? "sum" : "max") + ".i";
                return path + " " + pick(NUMERIC_OPS) + " " + value(t, random.one_in(2) ? RLM_PROPERTY_TYPE_INT : RLM_PROPERTY_TYPE_DOUBLE);
            }
            case 9: {
                // Dictionaries: a key, all keys, all values.
                static const char* const keys[] = {"'a'", "'b'", "'k1'", "'key'", "''"};
                std::string dict = random.one_in(2) ? "dii" : "dm";
                auto type = dict == "dii" ? RLM_PROPERTY_TYPE_INT : RLM_PROPERTY_TYPE_MIXED;
                switch (random.below(3)) {
                    case 0:
                        return compare(t, dict + "[" + pick(keys) + "]", type);
                    case 1:
                        return compare(t, dict + ".@keys", RLM_PROPERTY_TYPE_STRING);
                    default:
                        return compare(t, (random.one_in(3) ? "ALL " : "") + dict + ".@values", type);
                }
            }
            case 10: {
                // Backlinks.
                static const char* const paths[] = {"@links.T.q", "@links.T.qs", "@links.Q.link", "@links.Q.links", "@links"};
                std::string path = paths[random.below(std::size(paths))];
                if (path == "@links" || random.one_in(2))
                    return path + "." + (random.one_in(2) ? "@count " : "@size ") + pick(NUMERIC_OPS) + " " + pick(INT_LITERALS, 4);
                if (path.rfind("@links.T", 0) == 0)
                    return compare(t, path + (random.one_in(2) ? ".v" : ".text"), random.one_in(2) ? RLM_PROPERTY_TYPE_INT : RLM_PROPERTY_TYPE_STRING);
                return compare(t, path + ".i", RLM_PROPERTY_TYPE_INT);
            }
            case 11: {
                auto& c = column(true);
                return std::string(c.name) + " IN " + list_value(t, c.type);
            }
            case 12: {
                static const char* const numeric[] = {"i", "i_n", "d", "f", "dec", "ts", "mixed", "_id"};
                static const realm_property_type_e types[] = {RLM_PROPERTY_TYPE_INT, RLM_PROPERTY_TYPE_INT,
                                                              RLM_PROPERTY_TYPE_DOUBLE, RLM_PROPERTY_TYPE_FLOAT,
                                                              RLM_PROPERTY_TYPE_DECIMAL128, RLM_PROPERTY_TYPE_TIMESTAMP,
                                                              RLM_PROPERTY_TYPE_INT, RLM_PROPERTY_TYPE_INT};
                size_t k = random.below(std::size(numeric));
                return std::string(numeric[k]) + " BETWEEN {" + value(t, types[k], true) + ", " + value(t, types[k], true) + "}";
            }
            case 13: {
                std::string sub = "$x.i " + std::string(pick(NUMERIC_OPS)) + " " + value(t, RLM_PROPERTY_TYPE_INT);
                if (random.one_in(2))
                    sub += " AND $x.s " + std::string(pick(STRING_OPS)) + " " + value(t, RLM_PROPERTY_TYPE_STRING);
                return "SUBQUERY(" + std::string(random.one_in(4) ? "@links.T.qs" : "links") + ", $x, " + sub + ").@count " +
                       pick(NUMERIC_OPS) + " " + pick(INT_LITERALS, 4);
            }
            case 14: {
                // Two columns.
                static const char* const pairs[][2] = {{"i", "i_n"}, {"d", "f"}, {"s", "s_n"}, {"i", "d"}, {"mixed", "i"},
                                                       {"mixed", "s"}, {"link", "link.link"}, {"i", "link.i"}, {"dec", "i"},
                                                       {"ts", "link.ts"}, {"s", "ls"}, {"i", "li.@max"}};
                auto& p = pairs[random.below(std::size(pairs))];
                bool strings = p[0][0] == 's';
                return std::string(p[0]) + " " + (strings ? pick(STRING_OPS) : pick(NUMERIC_OPS)) + " " + p[1];
            }
            case 15: {
                std::string path = random.one_in(3) ? "lm" : random.one_in(2) ? "dm" : "mixed";
                return path + ".@type " + (random.one_in(4) ? "IN {" + std::string(pick(TYPE_NAMES)) + ", " + pick(TYPE_NAMES) + "}"
                                                            : std::string(random.one_in(2) ? "== " : "!= ") + pick(TYPE_NAMES));
            }
            case 16:
                return random.one_in(2) ? "TRUEPREDICATE" : "FALSEPREDICATE";
            case 17: {
                auto& c = column(true);
                return std::string(c.name) + (random.one_in(2) ? " == NULL" : " != nil");
            }
            case 18:
                // A link to a given object, or to any of a list of them.
                return std::string(random.one_in(2) ? "link" : "links") + (random.one_in(3) ? " IN " + list_value(t, RLM_PROPERTY_TYPE_OBJECT)
                                                                                             : " == " + value(t, RLM_PROPERTY_TYPE_OBJECT));
            case 19:
                return "NOT " + predicate(t, depth - 1);
            case 20:
                return compare(t, random.one_in(2) ? "s.@size" : "bin.@count", RLM_PROPERTY_TYPE_INT);
            default:
                return "!(" + predicate(t, depth - 1) + ")";
        }
    }

    /// SORT, DISTINCT and LIMIT at the end of a query.
    std::string suffix()
    {
        static const char* const sorts[] = {"i", "i_n", "s", "s_n", "d", "f", "dec", "ts", "b", "oid", "uuid", "mixed", "link.i", "_id"};
        std::string s;
        for (int n = 0; n < 3 && random.one_in(3); ++n) {
            switch (random.below(3)) {
                case 0: {
                    s += " SORT(";
                    for (size_t i = 0, k = 1 + random.below(2); i < k; ++i)
                        s += std::string(i ? ", " : "") + sorts[random.below(std::size(sorts))] +
                             (random.one_in(2) ? " ASC" : " DESCENDING");
                    s += ")";
                    break;
                }
                case 1:
                    s += std::string(" DISTINCT(") + sorts[random.below(std::size(sorts))] + ")";
                    break;
                default:
                    s += " LIMIT(" + std::to_string(1 + random.below(5)) + ")";
                    break;
            }
        }
        return s;
    }
};

// ---- Random operations ----

struct Driver {
    Random random;
    Values values{random};
    Ptr<realm_t> realm;
    /// A second realm of the same file, behind `realm` until it reads: references are resolved there too.
    Ptr<realm_t> other;
    realm_class_key_t q = 0, t = 0;
    std::map<std::string, realm_property_info_t> qp, tp;
    std::vector<int64_t> ids;
    std::vector<realm_object_key_t> keys;
    std::vector<int64_t> t_ids;
    int64_t next_id = 0;
    Generator gen{random, values, ids};
    /// Results kept across operations, with what made them. They are read again after later changes.
    std::vector<std::pair<std::string, Ptr<realm_results_t>>> held;

    explicit Driver(uint64_t seed)
        : random{seed}
    {
    }

    void load(realm_class_key_t cls, std::map<std::string, realm_property_info_t>& out)
    {
        std::vector<realm_property_info_t> props(64);
        size_t n = 0;
        check(realm_get_class_properties(realm.get(), cls, props.data(), props.size(), &n), "realm_get_class_properties");
        for (size_t i = 0; i < n; ++i)
            out[props[i].name] = props[i];
    }

    realm_value_t link_to(realm_class_key_t cls, realm_object_key_t key) const
    {
        realm_value_t link{};
        link.type = RLM_TYPE_LINK;
        link.link = {cls, key};
        return link;
    }

    /// A value for a column, or null where the column can have one.
    realm_value_t value_for(const realm_property_info_t& p)
    {
        if ((p.flags & RLM_PROPERTY_NULLABLE) && random.one_in(6))
            return values.null();
        if (p.type == RLM_PROPERTY_TYPE_OBJECT)
            return values.links.empty() ? values.null() : values.get(RLM_PROPERTY_TYPE_OBJECT);
        realm_value_t v = values.get(p.type);
        // A property of any type gets no link: deleting an object then goes wrong in the C++ code (collections_probe).
        // With a search index it gets no float, double or decimal either: the C++ code leaves the index as it is when
        // the new value equals the old one, such as 1.5 as a float and as a double, though the index has the type.
        auto numeric = [](const realm_value_t& v) {
            return v.type == RLM_TYPE_FLOAT || v.type == RLM_TYPE_DOUBLE || v.type == RLM_TYPE_DECIMAL128;
        };
        bool indexed = p.collection_type == RLM_COLLECTION_TYPE_NONE && (p.flags & RLM_PROPERTY_INDEXED);
        while (v.type == RLM_TYPE_LINK || (indexed && p.type == RLM_PROPERTY_TYPE_MIXED && numeric(v)))
            v = values.get(p.type);
        return v;
    }

    Ptr<realm_object_t> q_object(size_t ndx)
    {
        auto obj = own(realm_get_object(realm.get(), q, keys[ndx]));
        check(bool(obj), "realm_get_object");
        return obj;
    }

    void fill(realm_object_t* obj, const realm_property_info_t& p)
    {
        switch (p.collection_type) {
            case RLM_COLLECTION_TYPE_NONE:
                std::printf(" %s=", p.name);
                {
                    auto v = value_for(p);
                    print_value(v);
                    if (!realm_set_value(obj, p.key, v, false))
                        print_error();
                }
                return;
            case RLM_COLLECTION_TYPE_LIST: {
                auto list = own(realm_get_list(obj, p.key));
                check(bool(list), "realm_get_list");
                size_t size = 0;
                realm_list_size(list.get(), &size);
                if (size > 0 && random.one_in(3)) {
                    size_t at = random.below(size);
                    std::printf(" %s-[%zu]", p.name, at);
                    if (!realm_list_erase(list.get(), at))
                        print_error();
                    return;
                }
                for (size_t n = 1 + random.below(3); n > 0; --n) {
                    auto v = value_for(p);
                    if (v.type == RLM_TYPE_NULL && !(p.flags & RLM_PROPERTY_NULLABLE))
                        continue;
                    size_t at = random.below(size + 1);
                    std::printf(" %s+[%zu]", p.name, at);
                    print_value(v);
                    if (!realm_list_insert(list.get(), at, v))
                        print_error();
                    else
                        ++size;
                }
                return;
            }
            case RLM_COLLECTION_TYPE_SET: {
                auto set = own(realm_get_set(obj, p.key));
                check(bool(set), "realm_get_set");
                auto v = value_for(p);
                size_t index = 0;
                bool done = false;
                bool erase = random.one_in(3);
                std::printf(" %s%s", p.name, erase ? "-" : "+");
                print_value(v);
                if (!(erase ? realm_set_erase(set.get(), v, &done) : realm_set_insert(set.get(), v, &index, &done)))
                    print_error();
                return;
            }
            case RLM_COLLECTION_TYPE_DICTIONARY: {
                auto dict = own(realm_get_dictionary(obj, p.key));
                check(bool(dict), "realm_get_dictionary");
                static const char* const keys[] = {"a", "b", "k1", "key", ""};
                std::string key = keys[random.below(std::size(keys))];
                realm_value_t k = values.of(key);
                auto v = value_for(p);
                size_t index = 0;
                bool done = false;
                std::printf(" %s[%s]=", p.name, k.string.data);
                print_value(v);
                if (!realm_dictionary_insert(dict.get(), k, v, &index, &done))
                    print_error();
                return;
            }
        }
    }

    void create_q()
    {
        auto obj = own(realm_object_create_with_primary_key(realm.get(), q, values.of(next_id)));
        check(bool(obj), "realm_object_create_with_primary_key");
        std::printf("create Q %" PRId64, next_id);
        ids.push_back(next_id++);
        keys.push_back(realm_object_get_key(obj.get()));
        values.links.push_back(link_to(q, keys.back()));
        for (auto& [name, p] : qp) {
            if (name != "_id" && p.type != RLM_PROPERTY_TYPE_LINKING_OBJECTS && random.one_in(2))
                fill(obj.get(), p);
        }
        std::printf("\n");
    }

    void create_t()
    {
        auto obj = own(realm_object_create_with_primary_key(realm.get(), t, values.of(next_id)));
        check(bool(obj), "realm_object_create_with_primary_key");
        std::printf("create T %" PRId64, next_id);
        t_ids.push_back(next_id++);
        for (auto& [name, p] : tp) {
            if (name == "_id")
                continue;
            if (name == "text") {
                static const char* const texts[] = {"the quick brown fox", "a dog", "Fox and dog", "élan vital", "",
                                                    "jumps over the lazy dog", "brown"};
                std::string s = texts[random.below(std::size(texts))];
                std::printf(" text=\"%s\"", s.c_str());
                if (!realm_set_value(obj.get(), p.key, values.of(s), false))
                    print_error();
                continue;
            }
            fill(obj.get(), p);
        }
        std::printf("\n");
    }

    void change()
    {
        if (ids.empty() || random.one_in(5))
            return random.one_in(4) ? create_t() : create_q();
        size_t ndx = random.below(ids.size());
        auto obj = q_object(ndx);
        if (random.one_in(15) && ids.size() > 10) {
            std::printf("delete Q %" PRId64, ids[ndx]);
            if (!realm_object_delete(obj.get()))
                print_error();
            std::printf("\n");
            ids.erase(ids.begin() + ndx);
            keys.erase(keys.begin() + ndx);
            values.links.erase(values.links.begin() + ndx);
            return;
        }
        std::printf("change Q %" PRId64, ids[ndx]);
        for (size_t n = 1 + random.below(3); n > 0; --n) {
            auto it = qp.begin();
            std::advance(it, 1 + random.below(qp.size() - 1));
            if (it->second.type != RLM_PROPERTY_TYPE_LINKING_OBJECTS && it->first != "_id")
                fill(obj.get(), it->second);
        }
        std::printf("\n");
    }

    void print_ids(realm_results_t* r)
    {
        size_t count = 0;
        if (!realm_results_count(r, &count))
            return print_error();
        std::printf(" [%zu]", count);
        for (size_t i = 0; i < count; ++i) {
            auto obj = own(realm_results_get_object(r, i));
            if (!obj) {
                print_error();
                continue;
            }
            realm_value_t id{};
            if (realm_get_value(obj.get(), qp.count("_id") ? realm_object_get_table(obj.get()) == q ? qp["_id"].key : tp["_id"].key : 0, &id))
                std::printf(" %" PRId64, id.integer);
            else
                print_error();
        }
    }

    /// A random predicate, with its object literals, written as O#<index>;, made O<key>.
    std::string predicate(Text& t, int depth)
    {
        std::string s = gen.predicate(t, depth);
        for (size_t at; (at = s.find("O#")) != std::string::npos;) {
            size_t end = s.find(';', at);
            size_t ndx = std::stoul(s.substr(at + 2, end - at - 2));
            s.replace(at, end + 1 - at, "O" + std::to_string(keys[ndx % keys.size()]));
        }
        return s;
    }

    bool report(bool ok)
    {
        if (!ok)
            print_error();
        return ok;
    }

    /// `of` is the property for results of primitive values: the C++ code ignores the column then.
    void aggregates(realm_results_t* r, const realm_property_info_t* of = nullptr)
    {
        static const char* const columns[] = {"i", "i_n", "d", "f", "dec", "ts", "mixed", "s", "b"};
        auto& p = of ? *of : qp[columns[random.below(std::size(columns))]];
        using Aggregate = bool (*)(realm_results_t*, realm_property_key_t, realm_value_t*, bool*);
        static const std::pair<const char*, Aggregate> fns[] = {
            {"min", realm_results_min}, {"max", realm_results_max}, {"sum", realm_results_sum}, {"avg", realm_results_average}};
        std::printf("\n  of %s:", p.name);
        for (auto [name, f] : fns) {
            realm_value_t v{};
            bool found = false;
            std::printf(" %s", name);
            if (!f(r, p.key, &v, &found)) {
                print_error();
                continue;
            }
            std::printf(" %d ", found);
            print_value(v);
        }
    }

    /// Keeps a copy of `r` now and then, for `read_held`.
    void hold(const std::string& what, realm_results_t* r)
    {
        if (!random.one_in(6))
            return;
        if (held.size() == 3)
            held.erase(held.begin() + random.below(3));
        held.emplace_back(what, own(static_cast<realm_results_t*>(realm_clone(r))));
        check(bool(held.back().second), "realm_clone");
    }

    /// Reads the results kept earlier: the C++ code brings them up to date with the changes since.
    void read_held()
    {
        for (auto& [what, r] : held) {
            std::printf("held %s", what.c_str());
            print_ids(r.get());
            if (random.one_in(3))
                aggregates(r.get());
            std::printf("\n");
        }
    }

    void results(Ptr<realm_results_t> r)
    {
        print_ids(r.get());
        if (random.one_in(2))
            aggregates(r.get());
        static const char* const sorts[] = {"i ASC", "s DESC", "d ASC, _id DESC", "mixed DESC", "link.i ASC", "ts ASC, b DESC"};
        static const char* const distincts[] = {"b", "i", "s_n", "mixed", "link", "i, b"};
        for (int step = 0; step < 3 && random.one_in(2); ++step) {
            Ptr<realm_results_t> next;
            switch (random.below(5)) {
                case 0: {
                    auto s = sorts[random.below(std::size(sorts))];
                    std::printf("\n  sort %s", s);
                    next.reset(realm_results_sort(r.get(), s));
                    break;
                }
                case 1: {
                    auto s = distincts[random.below(std::size(distincts))];
                    std::printf("\n  distinct %s", s);
                    next.reset(realm_results_distinct(r.get(), s));
                    break;
                }
                case 2: {
                    size_t n = 1 + random.below(5);
                    std::printf("\n  limit %zu", n);
                    next.reset(realm_results_limit(r.get(), n));
                    break;
                }
                case 3:
                    std::printf("\n  snapshot");
                    next.reset(realm_results_snapshot(r.get()));
                    break;
                default: {
                    Text t;
                    t.s = predicate(t, 1);
                    std::printf("\n  filter %s", t.s.c_str());
                    print_args(t);
                    std::fflush(stdout);
                    auto args = t.c_args();
                    auto query = own(realm_query_parse_for_results(r.get(), t.s.c_str(), args.size(), args.data()));
                    if (query)
                        next.reset(realm_results_filter(r.get(), query.get()));
                    break;
                }
            }
            if (!report(bool(next)))
                return;
            r = std::move(next);
            print_ids(r.get());
        }
        switch (random.below(6)) {
            case 0: {
                bool valid = false;
                if (report(realm_results_is_valid(r.get(), &valid)))
                    std::printf("\n  valid %d", int(valid));
                break;
            }
            case 1: {
                if (ids.empty())
                    break;
                size_t ndx = random.below(ids.size());
                auto obj = q_object(ndx);
                size_t at = 0;
                bool found = false;
                std::printf("\n  find %" PRId64, ids[ndx]);
                if (report(realm_results_find_object(r.get(), obj.get(), &at, &found)))
                    std::printf(" found %d at %zu", int(found), found ? at : 0);
                break;
            }
            case 2: {
                auto query = own(realm_results_get_query(r.get()));
                std::printf("\n  query of results");
                size_t count = 0;
                if (report(query && realm_query_count(query.get(), &count)))
                    std::printf(" count %zu description %s", count, realm_query_get_description(query.get()));
                break;
            }
            case 3: {
                auto frozen = own(realm_freeze(realm.get()));
                std::printf("\n  frozen");
                if (!report(bool(frozen)))
                    break;
                auto in_frozen = own(realm_results_resolve_in(r.get(), frozen.get()));
                size_t count = 0;
                if (report(in_frozen && realm_results_count(in_frozen.get(), &count)))
                    std::printf(" count %zu frozen %d", count, int(realm_is_frozen(in_frozen.get())));
                break;
            }
            case 4: {
                std::printf("\n  thread safe reference");
                auto tsr = own(realm_create_thread_safe_reference(r.get()));
                if (!report(bool(tsr)))
                    break;
                const bool there = random.one_in(2);
                std::printf(" in %s", there ? "other" : "same");
                auto resolved = own(realm_results_from_thread_safe_reference(there ? other.get() : realm.get(), tsr.get()));
                if (report(bool(resolved)))
                    print_ids(resolved.get());
                break;
            }
            default:
                break;
        }
    }

    /// The values of a collection of primitive values as results.
    void primitive_results(realm_results_t* r, const realm_property_info_t& p)
    {
        size_t count = 0;
        if (!report(realm_results_count(r, &count)))
            return;
        std::printf(" [%zu]", count);
        realm_value_t first{};
        for (size_t i = 0; i < count; ++i) {
            realm_value_t v{};
            std::printf(" ");
            if (!report(realm_results_get(r, i, &v)))
                continue;
            print_value(v);
            if (i == 0)
                first = v;
        }
        if (count) {
            size_t at = 0;
            bool found = false;
            std::printf("\n  find first");
            if (report(realm_results_find(r, &first, &at, &found)))
                std::printf(" found %d at %zu", int(found), found ? at : 0);
        }
        if (random.one_in(2))
            aggregates(r, &p);
    }

    /// A collection of one object as results.
    void collection_results(realm_object_t* obj, int64_t id)
    {
        static const char* const names[] = {"links", "lset", "li", "ld", "ls", "lm", "si", "ss", "dii", "dm"};
        auto& p = qp[names[random.below(std::size(names))]];
        std::printf("results of %s of %" PRId64, p.name, id);
        Ptr<realm_results_t> r;
        switch (p.collection_type) {
            case RLM_COLLECTION_TYPE_LIST: {
                auto list = own(realm_get_list(obj, p.key));
                check(bool(list), "realm_get_list");
                r.reset(realm_list_to_results(list.get()));
                break;
            }
            case RLM_COLLECTION_TYPE_SET: {
                auto set = own(realm_get_set(obj, p.key));
                check(bool(set), "realm_get_set");
                r.reset(realm_set_to_results(set.get()));
                break;
            }
            default: {
                auto dict = own(realm_get_dictionary(obj, p.key));
                check(bool(dict), "realm_get_dictionary");
                r.reset(realm_dictionary_to_results(dict.get()));
                break;
            }
        }
        if (report(bool(r))) {
            if (p.type == RLM_PROPERTY_TYPE_OBJECT) {
                hold(std::string(p.name) + " of " + std::to_string(id), r.get());
                results(std::move(r));
            }
            else {
                primitive_results(r.get(), p);
            }
        }
        std::printf("\n");
    }

    void print_args(const Text& t)
    {
        for (size_t i = 0; i < t.args.size(); ++i) {
            std::printf(" $%zu=", i);
            if (t.is_list[i])
                std::printf("{");
            for (size_t k = 0; k < t.args[i].size(); ++k) {
                if (k)
                    std::printf(",");
                print_value(t.args[i][k]);
            }
            if (t.is_list[i])
                std::printf("}");
        }
    }

    void query()
    {
        Text t;
        bool on_t = random.one_in(8);
        if (on_t) {
            static const char* const ts[] = {"v > 3", "q.i == 1", "q == NULL", "qs.@count > 1", "ANY qs.s BEGINSWITH 'a'",
                                             "text TEXT 'fox'", "text TEXT 'dog -fox'", "text TEXT 'bro*'", "text CONTAINS[c] 'DOG'",
                                             "q.link.i >= 0", "SUBQUERY(qs, $y, $y.i < 3).@count == 0"};
            t.s = ts[random.below(std::size(ts))];
        }
        else {
            t.s = predicate(t, int(random.below(3)));
        }
        if (!on_t)
            t.s += gen.suffix();
        std::printf("query %s %s", on_t ? "T" : "Q", t.s.c_str());
        print_args(t);
        auto args = t.c_args();
        auto query = own(realm_query_parse(realm.get(), on_t ? this->t : q, t.s.c_str(), args.size(), args.data()));
        if (!report(bool(query))) {
            std::printf("\n");
            return;
        }
        std::printf("\n  description %s", realm_query_get_description(query.get()));
        size_t count = 0;
        std::printf("\n  count");
        if (report(realm_query_count(query.get(), &count)))
            std::printf(" %zu", count);
        realm_value_t first{};
        bool found = false;
        std::printf(" first");
        if (report(realm_query_find_first(query.get(), &first, &found))) {
            std::printf(" %d ", found);
            print_value(first);
        }
        // Only for `Q`: the C++ code accepts backlinks of `Q` on `T`, and crashes when it describes them.
        if (!on_t && random.one_in(4)) {
            Text more;
            more.s = predicate(more, 0);
            std::printf("\n  and %s", more.s.c_str());
            print_args(more);
            auto margs = more.c_args();
            auto appended = own(realm_query_append_query(query.get(), more.s.c_str(), margs.size(), margs.data()));
            if (report(bool(appended))) {
                std::printf(" description %s", realm_query_get_description(appended.get()));
                query = std::move(appended);
            }
        }
        std::printf("\n  all");
        auto all = own(realm_query_find_all(query.get()));
        if (all && !on_t)
            hold(t.s, all.get());
        if (report(bool(all)) && !on_t)
            results(std::move(all));
        else if (all)
            print_ids(all.get());
        std::printf("\n");
    }

    /// A query of the links of one object.
    void list_query()
    {
        if (ids.empty())
            return;
        size_t ndx = random.below(ids.size());
        auto obj = q_object(ndx);
        if (random.one_in(4)) {
            // The objects of T that link to this one.
            auto back = own(realm_get_backlinks(obj.get(), t, tp["q"].key));
            size_t count = 0;
            std::printf("backlinks of %" PRId64, ids[ndx]);
            if (report(back && realm_results_count(back.get(), &count)))
                std::printf(" count %zu", count);
            if (back)
                hold("backlinks of " + std::to_string(ids[ndx]), back.get());
            std::printf("\n");
            return;
        }
        if (random.one_in(3))
            return collection_results(obj.get(), ids[ndx]);
        Text t;
        t.s = predicate(t, 1) + gen.suffix();
        const bool of_set = random.one_in(3);
        std::printf("%s of %" PRId64 " query %s", of_set ? "lset" : "links", ids[ndx], t.s.c_str());
        print_args(t);
        auto args = t.c_args();
        Ptr<realm_query_t> query;
        if (of_set) {
            auto set = own(realm_get_set(obj.get(), qp["lset"].key));
            check(bool(set), "realm_get_set");
            query.reset(realm_query_parse_for_set(set.get(), t.s.c_str(), args.size(), args.data()));
        }
        else {
            auto list = own(realm_get_list(obj.get(), qp["links"].key));
            check(bool(list), "realm_get_list");
            query.reset(realm_query_parse_for_list(list.get(), t.s.c_str(), args.size(), args.data()));
        }
        if (report(bool(query))) {
            std::printf("\n  description %s", realm_query_get_description(query.get()));
            auto all = own(realm_query_find_all(query.get()));
            if (report(bool(all)))
                print_ids(all.get());
        }
        std::printf("\n");
    }

    void delete_all()
    {
        Text t;
        t.s = predicate(t, 0);
        std::printf("delete all %s", t.s.c_str());
        print_args(t);
        auto args = t.c_args();
        auto query = own(realm_query_parse(realm.get(), q, t.s.c_str(), args.size(), args.data()));
        auto all = query ? own(realm_query_find_all(query.get())) : nullptr;
        if (report(bool(all)) && report(realm_results_delete_all(all.get()))) {
            // Find out which objects are left.
            std::vector<int64_t> left_ids;
            std::vector<realm_object_key_t> left_keys;
            std::vector<realm_value_t> left_links;
            for (size_t i = 0; i < ids.size(); ++i) {
                bool exists = false;
                auto obj = own(realm_object_find_with_primary_key(realm.get(), q, values.of(ids[i]), &exists));
                if (obj && exists) {
                    left_ids.push_back(ids[i]);
                    left_keys.push_back(keys[i]);
                    left_links.push_back(values.links[i]);
                }
            }
            realm_clear_last_error();
            std::printf(" left %zu", left_ids.size());
            ids = left_ids;
            keys = left_keys;
            values.links = left_links;
        }
        std::printf("\n");
        // `Values` picks links of any type from the objects there are.
        while (ids.size() < 5)
            create_q();
        return;
        std::printf("\n");
    }

    /// Each object of `Q` is found by the value of each column with a search index. The C++ code uses the index for
    /// `==`, so this shows an index that has lost an object.
    void check_indexes()
    {
        static const char* const columns[] = {"i", "i_n", "b", "s", "s_n", "ts", "oid", "uuid", "mixed"};
        auto id_key = qp["_id"].key;
        for (auto name : columns) {
            auto& p = qp[name];
            if (!(p.flags & RLM_PROPERTY_INDEXED))
                continue;
            std::string text = std::string(name) + " == $0";
            for (size_t i = 0; i < keys.size(); ++i) {
                auto obj = q_object(i);
                realm_value_t v{};
                check(realm_get_value(obj.get(), p.key, &v), "index check: realm_get_value");
                realm_query_arg_t arg{1, false, &v};
                auto query = own(realm_query_parse(realm.get(), q, text.c_str(), 1, &arg));
                auto all = query ? own(realm_query_find_all(query.get())) : nullptr;
                size_t count = 0;
                check(all && realm_results_count(all.get(), &count), "index check: query");
                bool found = false;
                for (size_t k = 0; k < count && !found; ++k) {
                    auto o = own(realm_results_get_object(all.get(), k));
                    realm_value_t id{};
                    check(o && realm_get_value(o.get(), id_key, &id), "index check: read an object found");
                    found = id.integer == ids[i];
                }
                if (!found) {
                    std::printf("index of %s does not find %" PRId64 " by ", name, ids[i]);
                    print_value(v);
                    std::printf("\n");
                    fail("index check: an object is not found");
                }
            }
        }
    }

    /// Fixed query strings, for each part of the grammar and for the errors of the parser. None of them compares a
    /// link with an indexed property or uses ==[c] on one, which the C++ code does not survive (see the header).
    void fixed_queries()
    {
        static const char* const queries[] = {
            "FALSEPREDICATE", "TRUEPREDICATE && i > 0", "NOT FALSEPREDICATE || i < 0", "i == -4", "i > 2 && i <= 6",
            "i BETWEEN {-1, 3}", "i IN {1, 2, 99}", "i_n != NULL", "i + 2 > d * 2", "i == 0x10", "i == 1.0",
            "i == 9223372036854775807", "i == 99999999999999999999", "i == 'str'", "d > 1.5e0", "d == inf",
            "d < -infinity", "d == nan", "f > 0.75", "f == NULL", "b == true", "b == FALSE", "b == nil",
            "s == 'alpha'", "s BEGINSWITH 'a'", "s ENDSWITH[c] 'A'", "s CONTAINS 'ta'", "s LIKE 'g?mm*'",
            "s LIKE[c] '*SIXTEEN'", "s_n == NULL", "s != ''", "s IN {'alpha', 'gamma'}", "s == 5", "s.@size > 4",
            "s.@size == 0", "ts > T1600200000:0", "ts == 2020-09-14@12:26:40:5000", "ts < 2020-09-20T00:00:00",
            "ts == NULL", "ts == 2020-13-40@00:00:00", "ts > 1600000000", "bin == B64\"aGVsbG8=\"",
            "bin == bin('hello')", "bin.@size == 5", "bin BEGINSWITH 'he'", "bin == B64\"!!\"",
            "oid == oid(5f0f3ebd2d5e5a0e1c3e7a4b)", "oid == NULL", "oid == 'x'",
            "uuid == uuid(3b241101-e2bb-4255-8caf-4136c566a962)", "uuid != NULL", "dec > 20", "dec == 14.0",
            "dec < -1E10", "dec == NULL", "mixed == 3", "mixed == 'gamma'", "mixed.@type == 'string'",
            "mixed.@type == 'numeric'", "mixed.@type IN {'int', 'null'}", "mixed.@size == 0", "link.i > 3",
            "link == NULL", "link.@count == 1", "links.i == 6", "ALL links.i > 2", "NONE links.i == 0",
            "links.@count > 1", "links.@size == 0", "links.@max.i > 10", "links.@min.i == 0", "links.@sum.i > 5",
            "links.@avg.i >= 4.5", "li.@max > 10", "li.@sum == 0", "li.@avg > 3", "li[0] == 0", "li[LAST] > 5",
            "li[FIRST] == 0", "li[SIZE] == 3", "ANY li == 6", "li == ALL {}", "ls ==[c] 'BETA'", "ls.@size == 1",
            "dii['k'] == 5", "dii.@keys == 'k'", "dii.@values == 1", "dii.@size == 1", "dm.n > 5",
            "dm['s'] == 'str'", "dm.@keys == 'n'", "dm.@type == 'dictionary'", "@links.T.q.v > 0", "@links.T.q != O0", "@links.Q.link == {O0, O1}",
            "@links.T.qs.@count > 1", "link.@links.Q.link.@count > 0", "@links.@count == 0",
            "SUBQUERY(links, $x, $x.i > 6).@count > 0", "SUBQUERY(links, $x, $x.i > 6 && $x.i < 12).@size == 1",
            "TRUEPREDICATE SORT(d DESC) LIMIT(3)", "i > 0 SORT(s ASC, d DESC) DISTINCT(s)",
            "TRUEPREDICATE DISTINCT(link.i) SORT(i DESC)", "TRUEPREDICATE LIMIT(0)", "TRUEPREDICATE SORT(links.i ASC)",
            "TRUEPREDICATE SORT(nope ASC)", "nope == 1", "i.x == 1", "s.@values == 'a'", "links.@max.nope > 1",
            "links.@sum.s > 1", "i.@sum > 1", "li[0][1] == 1", "link[0] == 1", "@links.X.q.@count > 0",
            "@links.T.nope.v > 0", "SUBQUERY(i, $x, $x == 1).@count > 0", "SUBQUERY(links, $x, $y.i > 1).@count > 0",
            "i == $0", "i == ANY $0", "s ==[c] 5", "i LIKE 'x'", "b > true", "links.i == 'a'", "link == 'str'",
            "ts == 'str'", "oid > oid(5f0f3ebd2d5e5a0e1c3e7a4b)", "i == i", "1 == 1", "'a' == s", "d * 2 > 'x'",
            "i BETWEEN {1}", "ls BETWEEN {1, 2}",
            // Found by comparing 100,000 strings of a generator.
            "link == {}", "link == ALL {}", "ts < T0:1000000000", "ts > T1:-2", "ts > T-5:0",
            "ts > 1950-12-31@23:59:59:5", "ts > 1899-01-01@00:00:00", "link == obj('no such class', 1)",
            "link != obj('a name of a class that is longer than the longest name that a class can have', 1)",
            "-nan < d", "+infinity > d", "d > ' 7'", "d == '1e3x'", "b == 'x'", "i == 010", "'1.5' < d", "s == 'a\\n'",
            "mixed > {1, 'a', null}", "NONE {1, 2} == li", "li IN li", "li == ls", "(i + 1) * -2 < d / 4 - i",
            "s == 'x' SORT(s[0] ASC, )", "i > 0 LIMIT(1) LIMIT($0)", "link.link == NULL", "links.link.@count > 0",
            // A copy of a query after a run, which has sorted the values of its constant list.
            "links.b == ANY {'true', 'x', false}", "links.s == ANY {'gamma', 'alpha', 'beta'}",
            // Two constants
            "oid.@type LIKE binary('ab')", "d.@type CONTAINS binary('ab')"};
        std::printf("no text");
        report(bool(own(realm_query_parse(realm.get(), q, nullptr, 0, nullptr))));
        std::printf("no order");
        auto all = own(realm_object_find_all(realm.get(), q));
        report(bool(own(realm_results_sort(all.get(), nullptr))));
        for (auto text : queries) {
            std::printf("fixed %s", text);
            std::fflush(stdout);
            auto query = own(realm_query_parse(realm.get(), q, text, 0, nullptr));
            if (report(bool(query))) {
                std::printf("\n  description %s", realm_query_get_description(query.get()));
                size_t count = 0;
                std::printf("\n  count");
                if (report(realm_query_count(query.get(), &count)))
                    std::printf(" %zu", count);
                // `find_all` copies the query, after the count has run it.
                std::printf("\n  all");
                auto all = own(realm_query_find_all(query.get()));
                if (report(bool(all)))
                    print_ids(all.get());
            }
            std::printf("\n");
        }
        // Arguments: the wrong type, out of range, a list for a scalar operator, and as a key path index.
        realm_value_t a[3]{};
        a[0].type = RLM_TYPE_STRING;
        a[0].string = {"x", 1};
        a[1].type = RLM_TYPE_INT;
        a[1].integer = 1;
        a[2].type = RLM_TYPE_INT;
        a[2].integer = 2;
        const realm_query_arg_t string_arg{1, false, &a[0]};
        const realm_query_arg_t list_arg{2, true, &a[1]};
        const WithArgs with_args[] = {
            {"i > $0", 1, {string_arg, {}}},
            {"i == $3", 1, {string_arg, {}}},
            {"i == $0", 1, {list_arg, {}}},
            {"i IN $0", 1, {list_arg, {}}},
            {"li[$1] > 0 && s != $0", 2, {string_arg, {1, false, &a[1]}}},
        };
        run_with_args(q, with_args, std::size(with_args));

        // An argument of each type, where the parser looks at the type: compared, as an index, as a key path, as a
        // coordinate, as a shape, and as a list. The last value has no type that exists.
        realm_value_t values[] = {{}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}};
        for (size_t i = 0; i < std::size(values); ++i)
            values[i].type = i <= RLM_TYPE_UUID ? realm_value_type_e(i) : RLM_TYPE_STRING;
        values[RLM_TYPE_INT].integer = 1;
        values[RLM_TYPE_BOOL].boolean = true;
        values[RLM_TYPE_STRING].string = {"i", 1};
        values[RLM_TYPE_BINARY].binary = {reinterpret_cast<const uint8_t*>("xyz"), 3};
        values[RLM_TYPE_TIMESTAMP].timestamp = {1600000000, 5};
        values[RLM_TYPE_FLOAT].fnum = 1.5f;
        values[RLM_TYPE_DOUBLE].dnum = 0.5;
        values[RLM_TYPE_DECIMAL128].decimal128 = {{12, 0x3040000000000000}};
        values[RLM_TYPE_LINK].link = {q, 1};
        values[12].string = {"geoCircle([0.5, 0.5], 0.01)", 27};
        values[13].string = {"geoBox([0, 0], [2, 2]) x", 24};
        values[14].string = {nullptr, 0};
        values[15].string = {"links.i", 7};
        values[16].type = realm_value_type_e(99);
        std::vector<WithArgs> typed;
        for (auto& v : values) {
            for (const char* text : {"dm.@values == $0", "li[$0] > 0", "dm[$0] == 1"})
                typed.push_back({text, 1, {{1, false, &v}, {}}});
            // C++ does not survive an empty key path.
            if (v.type != RLM_TYPE_STRING || v.string.size != 0)
                typed.push_back({"$K0 > 0", 1, {{1, false, &v}, {}}});
        }
        typed.push_back({"li[$0] > 0", 1, {list_arg, {}}});
        typed.push_back({"$K0 > 0", 1, {list_arg, {}}});
        typed.push_back({"$K1 > 0", 1, {list_arg, {}}});
        typed.push_back({"i IN $0", 1, {{0, true, &a[1]}, {}}});
        typed.push_back({"dm.@values IN $0", 1, {{std::size(values) - 1, true, values}, {}}});
        typed.push_back({"ANY $0 == i", 1, {string_arg, {}}});
        typed.push_back({"ALL $0 == i", 1, {list_arg, {}}});
        run_with_args(q, typed.data(), typed.size());
        typed.clear();
        for (auto& v : values) {
            for (const char* text : {"loc GEOWITHIN $0", "loc GEOWITHIN geoCircle([$0, 0], 1.0)"})
                typed.push_back({text, 1, {{1, false, &v}, {}}});
        }
        typed.push_back({"loc GEOWITHIN geoCircle([$0, 0], 1.0)", 1, {list_arg, {}}});
        bool found = false;
        realm_class_info_t info{};
        check(realm_find_class(realm.get(), "G", &found, &info) && found, "realm_find_class G");
        run_with_args(info.key, typed.data(), typed.size());
    }

    struct WithArgs {
        const char* text;
        size_t n;
        realm_query_arg_t args[2];
    };

    void run_with_args(realm_class_key_t cls, const WithArgs* with_args, size_t n)
    {
        for (size_t i = 0; i < n; ++i) {
            const auto& w = with_args[i];
            std::printf("fixed %s", w.text);
            std::fflush(stdout);
            auto query = own(realm_query_parse(realm.get(), cls, w.text, w.n, w.args));
            size_t count = 0;
            if (report(query && realm_query_count(query.get(), &count)))
                std::printf(" description %s count %zu", realm_query_get_description(query.get()), count);
            std::printf("\n");
        }
    }

    realm_property_key_t property(realm_class_key_t cls, const char* name)
    {
        bool found = false;
        realm_property_info_t info{};
        check(realm_find_property(realm.get(), cls, name, &found, &info) && found, "realm_find_property");
        return info.key;
    }

    /// Objects of `G` with points, and queries of them: shapes as text, rings that are not valid, the public names,
    /// and strings that do not parse.
    void geo_queries()
    {
        bool found = false;
        realm_class_info_t info{};
        check(realm_find_class(realm.get(), "G", &found, &info) && found, "realm_find_class G");
        const auto g = info.key;
        check(realm_find_class(realm.get(), "Loc", &found, &info) && found, "realm_find_class Loc");
        const auto loc_class = info.key;
        const auto n = property(g, "n"), loc = property(g, "loc");
        const auto type = property(loc_class, "type"), coordinates = property(loc_class, "coordinates");
        struct Point {
            const char* type;
            std::vector<double> coordinates;
        };
        // The last ones are not points: no location, another type, too few or too many coordinates.
        const Point points[] = {{"Point", {0.5, 0.5}},  {"Point", {10, 10}},   {"Point", {-170, 80}},
                                {"Point", {0, 0}},      {"Point", {1.5, 1.5}}, {"Point", {179.9, -89.9}},
                                {"Point", {2.5, 0.5}},  {"", {}},              {"Polygon", {1, 1}},
                                {"Point", {1}},         {"Point", {1, 1, 7}}};
        for (size_t i = 0; i < std::size(points); ++i) {
            auto obj = own(realm_object_create_with_primary_key(realm.get(), g, values.of(int64_t(1000 + i))));
            check(bool(obj), "realm_object_create_with_primary_key G");
            check(realm_set_value(obj.get(), n, values.of(int64_t(i)), false), "realm_set_value G.n");
            if (!*points[i].type)
                continue;
            auto embedded = own(realm_set_embedded(obj.get(), loc));
            check(bool(embedded), "realm_set_embedded");
            check(realm_set_value(embedded.get(), type, values.of(std::string(points[i].type)), false),
                  "realm_set_value Loc.type");
            auto list = own(realm_get_list(embedded.get(), coordinates));
            check(bool(list), "realm_get_list Loc.coordinates");
            for (size_t k = 0; k < points[i].coordinates.size(); ++k) {
                realm_value_t v{};
                v.type = RLM_TYPE_DOUBLE;
                v.dnum = points[i].coordinates[k];
                check(realm_list_insert(list.get(), k, v), "realm_list_insert");
            }
        }
        static const char* const queries[] = {
            "where GEOWITHIN geoCircle([0.5, 0.5], 0.01)",
            "loc GEOWITHIN geoCircle([0, 0], 0.5) && num > 0",
            "loc GEOWITHIN geoCircle([-170.0, 80.0], 3.14159)",
            "loc GEOWITHIN geoCircle([0, 0], -1)",
            "loc GEOWITHIN geoCircle([200, 0], 0.1)",
            "loc GEOWITHIN geoCircle([0, 95], 0.1)",
            "loc GEOWITHIN geoBox([0, 0], [2, 2])",
            "loc GEOWITHIN geoBox([2, 2], [0, 0])",
            "loc GEOWITHIN geoBox([-180.0, -90.0], [180.0, 90.0])",
            "loc GEOWITHIN geoBox([-180, -90], [180, 90])",
            "where GEOWITHIN geoBox([0.2, 0.2], [3, 1])",
            "loc GEOWITHIN geoPolygon({[0, 0], [3, 0], [3, 3], [0, 3], [0, 0]})",
            "loc GEOWITHIN geoPolygon({[0, 0], [3, 0], [3, 3], [0, 3], [0, 0]}, {[0.25, 0.25], [0.75, 0.25], "
            "[0.75, 0.75], [0.25, 0.75], [0.25, 0.25]})",
            "loc GEOWITHIN geoPolygon({[-1.0, -1.0], [3, -1.0], [3, 3], [-1.0, 3], [-1.0, -1.0]}, {[1, 1], [2, 1], [2, 2], "
            "[1, 2], [1, 1]}, {[2.2, 0.2], [2.8, 0.2], [2.8, 0.8], [2.2, 0.8], [2.2, 0.2]})",
            "loc GEOWITHIN geoPolygon({[0, 0], [3, 0], [3, 3], [0, 3]})",
            "loc GEOWITHIN geoPolygon({[0, 0], [3, 0], [0, 0]})",
            "loc GEOWITHIN geoPolygon({[0, 0], [3, 0], [3, 0], [3, 3], [0, 3], [0, 0]})",
            "loc GEOWITHIN geoPolygon({[0, 0], [3, 3], [3, 0], [0, 3], [0, 0]})",
            "loc GEOWITHIN geoPolygon({[0, 0], [3, 0], [3, 3], [0, 3], [0, 0]}, {[5, 5], [6, 5], [6, 6], [5, 5]})",
            "loc GEOWITHIN geoPolygon({[0, 0], [3, 0], [3, 3], [0, 3], [0, 0]}, {[0, 0], [3, 0], [3, 3], [0, 3], "
            "[0, 0]})",
            "loc GEOWITHIN geoPolygon({[0, 0], [200, 0], [3, 3], [0, 0]})",
            "loc GEOWITHIN geoPolygon({})",
            "NOT loc GEOWITHIN geoBox([0, 0], [2, 2])",
            "loc GEOWITHIN geoBox([0, 0], [2, 2]) || num == 9",
            "num GEOWITHIN geoBox([0, 0], [2, 2])",
            "loc.type GEOWITHIN geoBox([0, 0], [2, 2])",
            "loc GEOWITHIN geoBox([0, 0])",
            "loc GEOWITHIN geoSphere([0, 0], 1)",
            "loc GEOWITHIN $0",
            "loc.coordinates.@count == 2 SORT(num DESC)",
            "where.type == 'Point' && num BETWEEN {1, 4}",
            "@links.G.loc.num > 0",
            "nope GEOWITHIN geoBox([0, 0], [2, 2])",
            // Strings that do not parse, or that the parser turns away.
            "", " ", "num ==", "num == 'unterminated", "(num > 1", "num > 1)", "num > 1 &&", "&& num > 1",
            "num > 1 SORT(", "num > 1 SORT(num)", "num > 1 LIMIT(-1)", "num > 1 LIMIT(x)", "num > 1 DISTINCT()",
            "num == $", "num == $x", "num == 1 2", "num === 1", "num => 1", "num == 1e", "num == 0x", "num == 1.2.3",
            "\"num\" == 1", "num == 'a\\'", "num == '\\u00'", "num == \"\\x\"", "@", "@links", "$0",
            "num == T1:", "num == 2020-01-01@", "num == B64\"", "num == oid(1)", "num == uuid(1)", "{1, 2} == num",
            "SUBQUERY(", "SUBQUERY(loc, $x, $x.type == 'Point').@count > 0", "TRUEPREDICATE &&", "ANY ALL num == 1",
            "num IN {", "num BETWEEN {1, 2, 3}", "num.@sum.@count > 1", "\t num\n == \r 1", "num == -", "num == +1",
            "num == 1 // comment"};
        for (auto text : queries) {
            std::printf("geo %s", text);
            std::fflush(stdout);
            auto query = own(realm_query_parse(realm.get(), g, text, 0, nullptr));
            if (report(bool(query))) {
                std::printf("\n  description %s", realm_query_get_description(query.get()));
                size_t count = 0;
                std::printf("\n  count");
                if (report(realm_query_count(query.get(), &count)))
                    std::printf(" %zu", count);
                auto results = own(realm_query_find_all(query.get()));
                if (report(bool(results))) {
                    std::printf("\n  found");
                    size_t size = 0;
                    if (report(realm_results_count(results.get(), &size))) {
                        for (size_t i = 0; i < size; ++i) {
                            realm_value_t v{};
                            auto obj = own(realm_results_get_object(results.get(), i));
                            if (report(bool(obj)) && report(realm_get_value(obj.get(), n, &v)))
                                std::printf(" %" PRId64, v.integer);
                        }
                    }
                }
            }
            std::printf("\n");
        }
        invalid_polygons(g);
    }

    // Polygons with errors that the geometry library finds, which it also writes to the logger. It keeps the logger that
    // was the default one when it first wrote a message, so the second callback is not called.
    void invalid_polygons(realm_class_key_t g)
    {
        static const char* const polygons[] = {
            "{[0, 0], [3, 0], [3, 3], [0, 3], [0, 0]}, {[1, 1], [5, 1], [5, 2], [1, 2], [1, 1]}",
            "{[0, 0], [3, 0], [3, 3], [0, 3], [0, 0]}, {[1, 1], [2, 1], [1, 2], [1, 1]}, {[1, 1], [2, 1], [2, 0.5], [1, 1]}",
            "{[0, 0], [3, 0], [1, 1], [3, 3], [1, 1], [0, 3], [0, 0]}",
            "{[0, 0], [3, 3], [3, 0], [0, 3], [0, 0]}"};
        static const char* const names[] = {"first", "second"};
        for (auto name : names) {
            realm_set_log_callback(
                [](realm_userdata_t name, const char* category, realm_log_level_e level, const char* message) {
                    // The messages of the database have its number, unlike these.
                    if (std::strncmp(message, "DB:", 3) != 0)
                        std::printf("\n  {%s %s %d %s}", static_cast<const char*>(name), category, int(level), message);
                },
                const_cast<char*>(name), nullptr);
            realm_set_log_level(RLM_LOG_LEVEL_ALL);
            for (auto polygon : polygons) {
                std::printf("polygon %s", polygon);
                auto text = std::string("loc GEOWITHIN geoPolygon(") + polygon + ")";
                auto query = own(realm_query_parse(realm.get(), g, text.c_str(), 0, nullptr));
                size_t count = 0;
                if (report(bool(query)) && report(realm_query_count(query.get(), &count)))
                    std::printf(" %zu", count);
                std::printf("\n");
            }
        }
        realm_set_log_callback(nullptr, nullptr, nullptr);
        realm_set_log_level(RLM_LOG_LEVEL_OFF);
    }

    void run(size_t operations)
    {
        check(realm_begin_write(realm.get()), "realm_begin_write");
        for (size_t n = 20 + random.below(200); n > 0; --n)
            random.one_in(4) ? create_t() : create_q();
        fixed_queries();
        geo_queries();
        bool writing = true;
        for (size_t i = 0; i < operations; ++i) {
            if (i % 100 == 99)
                check_indexes();
            switch (random.below(20)) {
                case 0:
                case 1:
                case 2:
                case 3:
                case 4:
                    if (!writing) {
                        std::printf("begin write\n");
                        check(realm_begin_write(realm.get()), "realm_begin_write");
                        writing = true;
                    }
                    change();
                    break;
                case 5:
                    if (writing) {
                        std::printf("commit\n");
                        check(realm_commit(realm.get()), "realm_commit");
                        writing = false;
                    }
                    break;
                case 6:
                    list_query();
                    break;
                case 7:
                    if (writing && ids.size() > 30 && random.one_in(4))
                        delete_all();
                    break;
                case 8:
                    read_held();
                    break;
                default:
                    query();
                    break;
            }
        }
        if (writing)
            check(realm_commit(realm.get()), "realm_commit");
        held.clear();
    }

    /// Opens `other`, and passes a realm through a thread-safe reference.
    void realm_reference(const char* path)
    {
        auto config = make_config(path, RLM_SCHEMA_MODE_AUTOMATIC);
        other.reset(realm_open(config.get()));
        check(bool(other), "realm_open other");
        // The reference resolves to the same realm, which is closed after: a third one.
        auto third = own(realm_open(config.get()));
        check(bool(third), "realm_open third");
        auto tsr = own(realm_create_thread_safe_reference(third.get()));
        check(bool(tsr), "realm_create_thread_safe_reference of a realm");
        auto scheduler = make_scheduler();
        auto again = own(realm_from_thread_safe_reference(tsr.get(), scheduler.get()));
        check(bool(again), "realm_from_thread_safe_reference");
        std::printf("realm reference: frozen %d closed %d\n", int(realm_is_frozen(again.get())), int(realm_is_closed(again.get())));
        check(realm_close(again.get()), "realm_close");
    }
};

int run(uint64_t seed, size_t operations, const char* path)
{
    realm_delete_files(path, nullptr);
    Random setup{seed ^ 0x5bd1e995u};
    const unsigned indexed = unsigned(setup.next()) & ((1u << INDEXABLE) - 1);
    const bool fulltext = setup.one_in(2);
    Schema schema(indexed, fulltext);
    auto config = make_config(path, RLM_SCHEMA_MODE_AUTOMATIC);
    realm_config_set_schema(config.get(), schema.schema.get());
    realm_config_set_schema_version(config.get(), 1);

    Driver driver(seed);
    driver.realm.reset(realm_open(config.get()));
    check(bool(driver.realm), "realm_open");
    for (auto [name, cls] : {std::pair{"Q", &driver.q}, std::pair{"T", &driver.t}}) {
        bool found = false;
        realm_class_info_t info{};
        check(realm_find_class(driver.realm.get(), name, &found, &info) && found, "realm_find_class");
        *cls = info.key;
    }
    driver.load(driver.q, driver.qp);
    driver.gen.mixed_indexed = driver.qp["mixed"].flags & RLM_PROPERTY_INDEXED;
    driver.load(driver.t, driver.tp);
    std::printf("indexed %03x fulltext %d\n", indexed, fulltext);
    driver.realm_reference(path);
    driver.run(operations);
    check(realm_close(driver.other.get()), "realm_close other");
    dump(driver.realm.get());
    check(realm_close(driver.realm.get()), "realm_close");
    return 0;
}

} // namespace

int main(int argc, char** argv)
{
    // Line by line, so that what was printed before a crash of the C++ code is in the file.
    std::setvbuf(stdout, nullptr, _IOLBF, 0);
    return probe_main(argc, argv, run);
}
