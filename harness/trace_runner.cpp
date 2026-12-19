// trace_runner — drives realm-core through a deterministic operation sequence
// and writes a .realm file. Compiled once per stack (oracle / hybrid); the two
// binaries must produce byte-identical output for the same trace.
//
// Every symbol used here is from upstream/src/realm.h (the stable C API), so the
// runner does not need to change as internals are ported.
//
// Usage: trace_runner <trace-file> <output.realm>

#include <realm.h>

#include <algorithm>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <map>
#include <sstream>
#include <string>
#include <vector>

#ifdef HARNESS_HYBRID
// Presence probe for the hybrid stack. Referencing it forces ld to extract the
// object from librealm_core_rs.a; without a reference the archive member is never
// pulled in and "the Rust is linked" becomes unobservable. `make hybrid` greps the
// linked binary for this symbol and fails the build if it is missing, because a
// silently-unlinked hybrid produces a green diff-test over pure C++.
extern "C" std::uint32_t realm_rs_units_ported();
#endif

namespace {

[[noreturn]] void fail(const std::string& what)
{
    realm_error_t err{};
    if (realm_get_last_error(&err)) {
        std::fprintf(stderr, "trace_runner: %s: realm error %d: %s\n", what.c_str(), int(err.error),
                     err.message ? err.message : "(no message)");
        realm_clear_last_error();
    }
    else {
        std::fprintf(stderr, "trace_runner: %s\n", what.c_str());
    }
    std::exit(1);
}

void check(bool ok, const char* what)
{
    if (!ok)
        fail(what);
}

// A scheduler that never delivers anything.
//
// realm-core only ships a built-in default scheduler for Apple (CFRunLoop) and
// Android (ALooper); on Linux realm_open() aborts with "No built-in scheduler
// implementation for this platform". The runner is single-threaded and has
// automatic change notifications off, so a scheduler that is always "on thread"
// and can never deliver notifications is behaviourally what the Apple default
// does for this program. It is set on every platform, in both stacks, so the
// oracle and hybrid stay configured identically; it changes no file bytes.
realm_scheduler_t* make_inert_scheduler()
{
    realm_scheduler_t* s = realm_scheduler_new(
        nullptr, nullptr, [](realm_userdata_t, realm_work_queue_t*) {}, [](realm_userdata_t) { return true; },
        [](const realm_userdata_t, const realm_userdata_t) { return true; },
        [](realm_userdata_t) { return false; });
    if (!s)
        fail("realm_scheduler_new");
    return s;
}

void set_inert_scheduler(realm_config_t* config)
{
    realm_scheduler_t* s = make_inert_scheduler();
    realm_config_set_scheduler(config, s);
    realm_release(s);
}

realm_value_t rv_int(int64_t v)
{
    realm_value_t val{};
    val.type = RLM_TYPE_INT;
#ifdef HARNESS_FAULT
    // Deliberate fault injection, enabled only by `make fault-check`.
    //
    // A gate that has never failed on this machine tells you nothing when it passes.
    // This perturbs one integer by one, which is the smallest realistic porting bug:
    // functionally almost invisible, and byte-visible exactly where element width is
    // decided. `make fault-check` builds a third stack with this on and REQUIRES
    // diff-test to report divergence. If it does not, the harness is not measuring
    // anything and every green result so far is meaningless.
    val.integer = v + 1;
#else
    val.integer = v;
#endif
    return val;
}

realm_value_t rv_bool(bool v)
{
    realm_value_t val{};
    val.type = RLM_TYPE_BOOL;
    val.boolean = v;
    return val;
}

realm_value_t rv_double(double v)
{
    realm_value_t val{};
    val.type = RLM_TYPE_DOUBLE;
    val.dnum = v;
    return val;
}

// The string must outlive the call; callers keep the backing std::string alive.
realm_value_t rv_string(const std::string& s)
{
    realm_value_t val{};
    val.type = RLM_TYPE_STRING;
    val.string.data = s.data();
    val.string.size = s.size();
    return val;
}

// ---------------------------------------------------------------------------
// Fixed schema. Deliberately minimal and deliberately covers the four scalar
// widths that realm packs differently on disk.
//
//   class T { _id: int (pk), i: int, s: string, d: double, b: bool }
// ---------------------------------------------------------------------------

struct Handles {
    realm_t* realm = nullptr;
    realm_class_key_t class_key{};
    realm_property_key_t pk_key{};
    realm_property_key_t i_key{};
    realm_property_key_t s_key{};
    realm_property_key_t d_key{};
    realm_property_key_t b_key{};

    // Only with `schema rich` (see below).
    bool rich = false;
    realm_class_key_t r_key{};
    std::map<std::string, realm_property_info_t> r_props;
};

// ---------------------------------------------------------------------------
// `schema rich` adds a second class that reaches the storage paths the scalar
// schema cannot: nullable columns, float, timestamp, decimal128, object id, uuid,
// binary, Mixed, a link, a list of ints, a set of strings, a dictionary of Mixed,
// and a list of links (which also creates backlink columns).
//
//   class R {
//     _id: int (pk)
//     oi: int?   f: float?   ts: timestamp?   dec: decimal128?
//     oid: objectId?   uid: uuid?   bin: binary?   os: string?
//     mix: mixed   link: R?
//     ints: list<int>   strs: set<string>   dict: dictionary<string, mixed>
//     links: list<R>
//   }
//
// Traces without the directive get exactly the original schema, so their
// output is unchanged by this extension.
// ---------------------------------------------------------------------------
constexpr int R_PROPS = 15;

realm_schema_t* make_schema(bool rich)
{
    static realm_property_info_t props[5];
    std::memset(props, 0, sizeof(props));

    props[0].name = "_id";
    props[0].public_name = "";
    props[0].type = RLM_PROPERTY_TYPE_INT;
    props[0].collection_type = RLM_COLLECTION_TYPE_NONE;
    props[0].link_target = "";
    props[0].link_origin_property_name = "";
    props[0].flags = RLM_PROPERTY_PRIMARY_KEY;

    auto scalar = [](realm_property_info_t& p, const char* name, realm_property_type_e type) {
        p.name = name;
        p.public_name = "";
        p.type = type;
        p.collection_type = RLM_COLLECTION_TYPE_NONE;
        p.link_target = "";
        p.link_origin_property_name = "";
        p.flags = RLM_PROPERTY_NORMAL;
    };
    scalar(props[1], "i", RLM_PROPERTY_TYPE_INT);
    scalar(props[2], "s", RLM_PROPERTY_TYPE_STRING);
    scalar(props[3], "d", RLM_PROPERTY_TYPE_DOUBLE);
    scalar(props[4], "b", RLM_PROPERTY_TYPE_BOOL);

    static realm_class_info_t cls;
    std::memset(&cls, 0, sizeof(cls));
    cls.name = "T";
    cls.primary_key = "_id";
    cls.num_properties = 5;
    cls.num_computed_properties = 0;
    cls.flags = RLM_CLASS_NORMAL;

    static realm_property_info_t rprops[R_PROPS];
    std::memset(rprops, 0, sizeof(rprops));
    auto rp = [](realm_property_info_t& p, const char* name, realm_property_type_e type,
                 realm_collection_type_e coll, int flags, const char* target = "") {
        p.name = name;
        p.public_name = "";
        p.type = type;
        p.collection_type = coll;
        p.link_target = target;
        p.link_origin_property_name = "";
        p.flags = flags;
    };
    constexpr auto NONE = RLM_COLLECTION_TYPE_NONE;
    constexpr int OPT = RLM_PROPERTY_NULLABLE;
    rp(rprops[0], "_id", RLM_PROPERTY_TYPE_INT, NONE, RLM_PROPERTY_PRIMARY_KEY);
    rp(rprops[1], "oi", RLM_PROPERTY_TYPE_INT, NONE, OPT);
    rp(rprops[2], "f", RLM_PROPERTY_TYPE_FLOAT, NONE, OPT);
    rp(rprops[3], "ts", RLM_PROPERTY_TYPE_TIMESTAMP, NONE, OPT);
    rp(rprops[4], "dec", RLM_PROPERTY_TYPE_DECIMAL128, NONE, OPT);
    rp(rprops[5], "oid", RLM_PROPERTY_TYPE_OBJECT_ID, NONE, OPT);
    rp(rprops[6], "uid", RLM_PROPERTY_TYPE_UUID, NONE, OPT);
    rp(rprops[7], "bin", RLM_PROPERTY_TYPE_BINARY, NONE, OPT);
    rp(rprops[8], "os", RLM_PROPERTY_TYPE_STRING, NONE, OPT);
    rp(rprops[9], "mix", RLM_PROPERTY_TYPE_MIXED, NONE, OPT);
    rp(rprops[10], "link", RLM_PROPERTY_TYPE_OBJECT, NONE, OPT, "R");
    rp(rprops[11], "ints", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_LIST, RLM_PROPERTY_NORMAL);
    rp(rprops[12], "strs", RLM_PROPERTY_TYPE_STRING, RLM_COLLECTION_TYPE_SET, RLM_PROPERTY_NORMAL);
    rp(rprops[13], "dict", RLM_PROPERTY_TYPE_MIXED, RLM_COLLECTION_TYPE_DICTIONARY, OPT);
    rp(rprops[14], "links", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_LIST, RLM_PROPERTY_NORMAL, "R");

    static realm_class_info_t classes[2];
    std::memset(classes, 0, sizeof(classes));
    classes[0] = cls;
    classes[1].name = "R";
    classes[1].primary_key = "_id";
    classes[1].num_properties = R_PROPS;
    classes[1].num_computed_properties = 0;
    classes[1].flags = RLM_CLASS_NORMAL;

    const realm_property_info_t* class_props[2] = {props, rprops};
    realm_schema_t* schema = realm_schema_new(classes, rich ? 2 : 1, class_props);
    if (!schema)
        fail("realm_schema_new");
    return schema;
}

Handles open_realm(const std::string& path, bool rich)
{
    realm_schema_t* schema = make_schema(rich);

    realm_config_t* config = realm_config_new();
    if (!config)
        fail("realm_config_new");
    realm_config_set_path(config, path.c_str());
    realm_config_set_schema(config, schema);
    realm_config_set_schema_version(config, 1);
    realm_config_set_schema_mode(config, RLM_SCHEMA_MODE_AUTOMATIC);
    // Notifications and the shared-realm cache introduce thread/scheduler state that
    // has no business influencing the bytes on disk. Off, in both stacks.
    realm_config_set_automatic_change_notifications(config, false);
    realm_config_set_cached(config, false);
    set_inert_scheduler(config);

    Handles h;
    h.realm = realm_open(config);
    realm_release(config);
    realm_release(schema);
    if (!h.realm)
        fail("realm_open");

    bool found = false;
    realm_class_info_t cls_info{};
    check(realm_find_class(h.realm, "T", &found, &cls_info), "realm_find_class");
    check(found, "class T not found after open");
    h.class_key = cls_info.key;

    auto prop = [&](const char* name) {
        bool ok = false;
        realm_property_info_t info{};
        check(realm_find_property(h.realm, h.class_key, name, &ok, &info), "realm_find_property");
        check(ok, "property not found");
        return info.key;
    };
    h.pk_key = prop("_id");
    h.i_key = prop("i");
    h.s_key = prop("s");
    h.d_key = prop("d");
    h.b_key = prop("b");

    if (rich) {
        h.rich = true;
        realm_class_info_t r_info{};
        check(realm_find_class(h.realm, "R", &found, &r_info), "realm_find_class R");
        check(found, "class R not found after open");
        h.r_key = r_info.key;
        size_t n = 0;
        std::vector<realm_property_info_t> infos(R_PROPS + 4);
        check(realm_get_class_properties(h.realm, h.r_key, infos.data(), infos.size(), &n),
              "realm_get_class_properties R");
        for (size_t k = 0; k < n; ++k)
            h.r_props[infos[k].name] = infos[k];
        check(h.r_props.size() == R_PROPS, "class R has unexpected property count");
    }
    return h;
}

// ---------------------------------------------------------------------------
// Value spelling for the rich verbs. One whitespace-free token per value.
//
//   null                     null (nullable props, Mixed, dictionary values)
//   int / float / double     decimal literal
//   bool                     0 | 1
//   string                   bytes as written; "" is the empty string
//   binary                   hex digits, even count; "" is empty
//   timestamp                <seconds>:<nanoseconds>
//   decimal128               <w0-hex>:<w1-hex>   (raw IEEE 754-2008 BID words)
//   objectId                 24 hex digits
//   uuid                     32 hex digits
//   link                     primary key of an existing R object
//   Mixed                    i:<int> s:<string> d:<double> b:<0|1> f:<float>
//                            t:<timestamp> o:<objectId> u:<uuid> or null
// ---------------------------------------------------------------------------

struct Val {
    realm_value_t v{};
    std::string str; // backing storage for string/binary
};

[[noreturn]] void bad_value(const std::string& tok, int lineno)
{
    fail("bad value '" + tok + "' at line " + std::to_string(lineno));
}

std::vector<uint8_t> parse_hex(const std::string& tok, int lineno)
{
    if (tok.size() % 2)
        bad_value(tok, lineno);
    std::vector<uint8_t> out;
    for (size_t k = 0; k < tok.size(); k += 2) {
        auto nib = [&](char c) -> int {
            if (c >= '0' && c <= '9')
                return c - '0';
            if (c >= 'a' && c <= 'f')
                return c - 'a' + 10;
            if (c >= 'A' && c <= 'F')
                return c - 'A' + 10;
            bad_value(tok, lineno);
        };
        out.push_back(uint8_t(nib(tok[k]) * 16 + nib(tok[k + 1])));
    }
    return out;
}

template <class T>
T parse_num(const std::string& tok, int lineno)
{
    std::istringstream is(tok);
    T x{};
    if (!(is >> x) || !is.eof())
        bad_value(tok, lineno);
    return x;
}

void parse_typed(Val& out, realm_property_type_e type, const std::string& tok, int lineno)
{
    realm_value_t& v = out.v;
    switch (type) {
        case RLM_PROPERTY_TYPE_INT:
            v = rv_int(parse_num<int64_t>(tok, lineno));
            return;
        case RLM_PROPERTY_TYPE_BOOL:
            v = rv_bool(parse_num<int>(tok, lineno) != 0);
            return;
        case RLM_PROPERTY_TYPE_FLOAT:
            v.type = RLM_TYPE_FLOAT;
            v.fnum = parse_num<float>(tok, lineno);
            return;
        case RLM_PROPERTY_TYPE_DOUBLE:
            v = rv_double(parse_num<double>(tok, lineno));
            return;
        case RLM_PROPERTY_TYPE_STRING:
            out.str = (tok == "\"\"") ? std::string() : tok;
            v = rv_string(out.str);
            return;
        case RLM_PROPERTY_TYPE_BINARY: {
            auto bytes = (tok == "\"\"") ? std::vector<uint8_t>() : parse_hex(tok, lineno);
            out.str.assign(bytes.begin(), bytes.end());
            v.type = RLM_TYPE_BINARY;
            v.binary.data = reinterpret_cast<const uint8_t*>(out.str.data());
            v.binary.size = out.str.size();
            return;
        }
        case RLM_PROPERTY_TYPE_TIMESTAMP: {
            auto colon = tok.find(':');
            if (colon == std::string::npos)
                bad_value(tok, lineno);
            v.type = RLM_TYPE_TIMESTAMP;
            v.timestamp.seconds = parse_num<int64_t>(tok.substr(0, colon), lineno);
            v.timestamp.nanoseconds = parse_num<int32_t>(tok.substr(colon + 1), lineno);
            return;
        }
        case RLM_PROPERTY_TYPE_DECIMAL128: {
            auto colon = tok.find(':');
            if (colon == std::string::npos)
                bad_value(tok, lineno);
            v.type = RLM_TYPE_DECIMAL128;
            v.decimal128.w[0] = std::stoull(tok.substr(0, colon), nullptr, 16);
            v.decimal128.w[1] = std::stoull(tok.substr(colon + 1), nullptr, 16);
            return;
        }
        case RLM_PROPERTY_TYPE_OBJECT_ID: {
            auto b = parse_hex(tok, lineno);
            if (b.size() != 12)
                bad_value(tok, lineno);
            v.type = RLM_TYPE_OBJECT_ID;
            std::memcpy(v.object_id.bytes, b.data(), 12);
            return;
        }
        case RLM_PROPERTY_TYPE_UUID: {
            auto b = parse_hex(tok, lineno);
            if (b.size() != 16)
                bad_value(tok, lineno);
            v.type = RLM_TYPE_UUID;
            std::memcpy(v.uuid.bytes, b.data(), 16);
            return;
        }
        default:
            bad_value(tok, lineno);
    }
}

realm_object_t* find_r(Handles& h, int64_t pk, int lineno)
{
    bool found = false;
    realm_object_t* obj = realm_object_find_with_primary_key(h.realm, h.r_key, rv_int(pk), &found);
    if (!found || !obj)
        fail("R object " + std::to_string(pk) + " not found at line " + std::to_string(lineno));
    return obj;
}

// Parse a value for property `prop` (element type for collections).
Val parse_value(Handles& h, const realm_property_info_t& prop, const std::string& tok, int lineno)
{
    Val out;
    if (tok == "null") {
        out.v.type = RLM_TYPE_NULL;
        return out;
    }
    if (prop.type == RLM_PROPERTY_TYPE_OBJECT) {
        realm_object_t* target = find_r(h, parse_num<int64_t>(tok, lineno), lineno);
        out.v.type = RLM_TYPE_LINK;
        out.v.link.target_table = h.r_key;
        out.v.link.target = realm_object_get_key(target);
        realm_release(target);
        return out;
    }
    if (prop.type == RLM_PROPERTY_TYPE_MIXED) {
        if (tok.size() < 2 || tok[1] != ':')
            bad_value(tok, lineno);
        const std::string rest = tok.substr(2);
        realm_property_type_e t;
        switch (tok[0]) {
            case 'i': t = RLM_PROPERTY_TYPE_INT; break;
            case 's': t = RLM_PROPERTY_TYPE_STRING; break;
            case 'd': t = RLM_PROPERTY_TYPE_DOUBLE; break;
            case 'b': t = RLM_PROPERTY_TYPE_BOOL; break;
            case 'f': t = RLM_PROPERTY_TYPE_FLOAT; break;
            case 't': t = RLM_PROPERTY_TYPE_TIMESTAMP; break;
            case 'o': t = RLM_PROPERTY_TYPE_OBJECT_ID; break;
            case 'u': t = RLM_PROPERTY_TYPE_UUID; break;
            default: bad_value(tok, lineno);
        }
        parse_typed(out, t, rest, lineno);
        return out;
    }
    parse_typed(out, prop.type, tok, lineno);
    return out;
}

const realm_property_info_t& r_prop(Handles& h, const std::string& name, int lineno)
{
    auto it = h.r_props.find(name);
    if (it == h.r_props.end())
        fail("unknown R property '" + name + "' at line " + std::to_string(lineno));
    return it->second;
}

// ---------------------------------------------------------------------------
// Trace language. Line-oriented; '#' and blank lines ignored.
//
//   begin
//   insert <pk:int> <i:int> <s:string-no-spaces> <d:double> <b:0|1>
//   erase  <pk:int>
//   commit
//
// Directives, only before the first `begin`:
//
//   schema rich      add class R (see above)
//   nocompact        skip realm_compact() before close, so the file keeps its
//                    free list and allocator slack. Compaction erases exactly the
//                    state erase_churn exists to test; this keeps it visible.
//
// With `schema rich` (value spellings above):
//
//   rinsert <pk>
//   rset    <pk> <prop> <value>              scalar props, incl. `link` and `mix`
//   rerase  <pk>
//   rlist_insert <pk> <ints|links> <index> <value>
//   rlist_set    <pk> <ints|links> <index> <value>
//   rlist_erase  <pk> <ints|links> <index>
//   rset_add     <pk> strs <value>
//   rset_remove  <pk> strs <value>
//   rdict_put    <pk> dict <key> <mixed-value>
//   rdict_erase  <pk> dict <key>
//
// Read-only (either schema; R needs `schema rich`):
//
//   query <T|R> <RQL to end of line>   print count, first match and all keys
//
// Any parse error or unknown verb is fatal — a trace that silently does nothing
// would pass diff-test while proving nothing.
// ---------------------------------------------------------------------------

// Drop a trailing `# comment`. On `query` lines a `#` inside a quoted RQL
// string literal ('...' or "...") is part of the query, not a comment.
void strip_comment(std::string& line)
{
    const auto first = line.find_first_not_of(" \t");
    const bool is_query = first != std::string::npos && line.compare(first, 6, "query ") == 0;
    char quote = 0;
    for (size_t i = 0; i < line.size(); ++i) {
        const char c = line[i];
        if (is_query && quote) {
            if (c == '\\' && i + 1 < line.size())
                ++i; // escaped character inside the literal
            else if (c == quote)
                quote = 0;
        }
        else if (is_query && (c == '\'' || c == '"')) {
            quote = c;
        }
        else if (c == '#') {
            line.erase(i);
            return;
        }
    }
}

void run_trace(Handles& h, std::istream& in)
{
    auto need_rich = [&](int lineno) {
        if (!h.rich)
            fail("rich verb without `schema rich` at line " + std::to_string(lineno));
    };
    std::string line;
    int lineno = 0;
    bool in_write = false;
    bool started = false;

    while (std::getline(in, line)) {
        ++lineno;
        strip_comment(line);
        std::istringstream ls(line);
        std::string verb;
        if (!(ls >> verb))
            continue;

        if (verb == "schema" || verb == "nocompact") {
            // Consumed by scan_directives(). One appearing later would have been
            // ignored there, silently changing what the trace means; refuse it.
            if (started)
                fail("directive after the first operation at line " + std::to_string(lineno));
            continue;
        }
        started = true;
        if (verb == "begin") {
            check(!in_write, "nested begin");
            check(realm_begin_write(h.realm), "realm_begin_write");
            in_write = true;
        }
        else if (verb == "commit") {
            check(in_write, "commit without begin");
            check(realm_commit(h.realm), "realm_commit");
            in_write = false;
        }
        else if (verb == "insert") {
            check(in_write, "insert outside write transaction");
            int64_t pk = 0, i = 0;
            std::string s;
            double d = 0;
            int b = 0;
            if (!(ls >> pk >> i >> s >> d >> b))
                fail("malformed insert at line " + std::to_string(lineno));
            // Fields are whitespace-delimited, so the empty string needs a spelling.
            // `""` is it; a zero-length column is not the same thing as a narrow one
            // and both need to be reachable from a trace.
            if (s == "\"\"")
                s.clear();

            realm_object_t* obj = realm_object_create_with_primary_key(h.realm, h.class_key, rv_int(pk));
            if (!obj)
                fail("realm_object_create_with_primary_key at line " + std::to_string(lineno));
            check(realm_set_value(obj, h.i_key, rv_int(i), false), "set i");
            check(realm_set_value(obj, h.s_key, rv_string(s), false), "set s");
            check(realm_set_value(obj, h.d_key, rv_double(d), false), "set d");
            check(realm_set_value(obj, h.b_key, rv_bool(b != 0), false), "set b");
            realm_release(obj);
        }
        else if (verb == "erase") {
            check(in_write, "erase outside write transaction");
            int64_t pk = 0;
            if (!(ls >> pk))
                fail("malformed erase at line " + std::to_string(lineno));
            bool found = false;
            realm_object_t* obj = realm_object_find_with_primary_key(h.realm, h.class_key, rv_int(pk), &found);
            if (!found || !obj)
                fail("erase: object not found at line " + std::to_string(lineno));
            check(realm_object_delete(obj), "realm_object_delete");
            realm_release(obj);
        }
        else if (verb == "rinsert") {
            need_rich(lineno);
            check(in_write, "rinsert outside write transaction");
            int64_t pk = 0;
            if (!(ls >> pk))
                fail("malformed rinsert at line " + std::to_string(lineno));
            realm_object_t* obj = realm_object_create_with_primary_key(h.realm, h.r_key, rv_int(pk));
            if (!obj)
                fail("rinsert at line " + std::to_string(lineno));
            realm_release(obj);
        }
        else if (verb == "rerase") {
            need_rich(lineno);
            check(in_write, "rerase outside write transaction");
            int64_t pk = 0;
            if (!(ls >> pk))
                fail("malformed rerase at line " + std::to_string(lineno));
            realm_object_t* obj = find_r(h, pk, lineno);
            check(realm_object_delete(obj), "realm_object_delete R");
            realm_release(obj);
        }
        else if (verb == "rset") {
            need_rich(lineno);
            check(in_write, "rset outside write transaction");
            int64_t pk = 0;
            std::string name, tok;
            if (!(ls >> pk >> name >> tok))
                fail("malformed rset at line " + std::to_string(lineno));
            const auto& prop = r_prop(h, name, lineno);
            if (prop.collection_type != RLM_COLLECTION_TYPE_NONE)
                fail("rset on a collection at line " + std::to_string(lineno));
            Val val = parse_value(h, prop, tok, lineno);
            realm_object_t* obj = find_r(h, pk, lineno);
            check(realm_set_value(obj, prop.key, val.v, false), "rset");
            realm_release(obj);
        }
        else if (verb == "rlist_insert" || verb == "rlist_set" || verb == "rlist_erase") {
            need_rich(lineno);
            check(in_write, "list op outside write transaction");
            int64_t pk = 0;
            std::string name, tok;
            size_t idx = 0;
            if (!(ls >> pk >> name >> idx))
                fail("malformed " + verb + " at line " + std::to_string(lineno));
            const auto& prop = r_prop(h, name, lineno);
            if (prop.collection_type != RLM_COLLECTION_TYPE_LIST)
                fail(verb + " on a non-list at line " + std::to_string(lineno));
            Val val;
            if (verb != "rlist_erase") {
                if (!(ls >> tok))
                    fail("malformed " + verb + " at line " + std::to_string(lineno));
                val = parse_value(h, prop, tok, lineno);
            }
            realm_object_t* obj = find_r(h, pk, lineno);
            realm_list_t* list = realm_get_list(obj, prop.key);
            if (!list)
                fail("realm_get_list at line " + std::to_string(lineno));
            if (verb == "rlist_insert")
                check(realm_list_insert(list, idx, val.v), "realm_list_insert");
            else if (verb == "rlist_set")
                check(realm_list_set(list, idx, val.v), "realm_list_set");
            else
                check(realm_list_erase(list, idx), "realm_list_erase");
            realm_release(list);
            realm_release(obj);
        }
        else if (verb == "rset_add" || verb == "rset_remove") {
            need_rich(lineno);
            check(in_write, "set op outside write transaction");
            int64_t pk = 0;
            std::string name, tok;
            if (!(ls >> pk >> name >> tok))
                fail("malformed " + verb + " at line " + std::to_string(lineno));
            const auto& prop = r_prop(h, name, lineno);
            if (prop.collection_type != RLM_COLLECTION_TYPE_SET)
                fail(verb + " on a non-set at line " + std::to_string(lineno));
            Val val = parse_value(h, prop, tok, lineno);
            realm_object_t* obj = find_r(h, pk, lineno);
            realm_set_t* set = realm_get_set(obj, prop.key);
            if (!set)
                fail("realm_get_set at line " + std::to_string(lineno));
            bool changed = false;
            size_t at = 0;
            if (verb == "rset_add")
                check(realm_set_insert(set, val.v, &at, &changed), "realm_set_insert");
            else
                check(realm_set_erase(set, val.v, &changed), "realm_set_erase");
            realm_release(set);
            realm_release(obj);
        }
        else if (verb == "rdict_put" || verb == "rdict_erase") {
            need_rich(lineno);
            check(in_write, "dictionary op outside write transaction");
            int64_t pk = 0;
            std::string name, key, tok;
            if (!(ls >> pk >> name >> key))
                fail("malformed " + verb + " at line " + std::to_string(lineno));
            const auto& prop = r_prop(h, name, lineno);
            if (prop.collection_type != RLM_COLLECTION_TYPE_DICTIONARY)
                fail(verb + " on a non-dictionary at line " + std::to_string(lineno));
            Val val;
            if (verb == "rdict_put") {
                if (!(ls >> tok))
                    fail("malformed rdict_put at line " + std::to_string(lineno));
                val = parse_value(h, prop, tok, lineno);
            }
            realm_object_t* obj = find_r(h, pk, lineno);
            realm_dictionary_t* dict = realm_get_dictionary(obj, prop.key);
            if (!dict)
                fail("realm_get_dictionary at line " + std::to_string(lineno));
            realm_value_t k = rv_string(key);
            size_t at = 0;
            bool changed = false;
            if (verb == "rdict_put")
                check(realm_dictionary_insert(dict, k, val.v, &at, &changed), "realm_dictionary_insert");
            else
                check(realm_dictionary_erase(dict, k, &changed), "realm_dictionary_erase");
            realm_release(dict);
            realm_release(obj);
        }
        else if (verb == "query") {
            // query <T|R> <RQL to end of line>
            // Prints one line to stdout: the trace line, the match count, the first
            // match, and every match's object key in result order. diff-test
            // diffs stdout between the stacks, so read-only paths (find, query
            // engine) are judged too -- they never change file bytes.
            std::string cls;
            if (!(ls >> cls) || (cls != "T" && cls != "R"))
                fail("malformed query at line " + std::to_string(lineno));
            if (cls == "R")
                need_rich(lineno);
            std::string rql;
            std::getline(ls, rql);
            if (rql.find_first_not_of(' ') == std::string::npos)
                fail("empty query at line " + std::to_string(lineno));
            realm_query_t* q =
                realm_query_parse(h.realm, cls == "T" ? h.class_key : h.r_key, rql.c_str(), 0, nullptr);
            if (!q)
                fail("realm_query_parse at line " + std::to_string(lineno));
            size_t count = 0;
            check(realm_query_count(q, &count), "realm_query_count");
            realm_value_t first{};
            bool found = false;
            check(realm_query_find_first(q, &first, &found), "realm_query_find_first");
            realm_results_t* res = realm_query_find_all(q);
            if (!res)
                fail("realm_query_find_all at line " + std::to_string(lineno));
            size_t n = 0;
            check(realm_results_count(res, &n), "realm_results_count");
            std::printf("query L%d count=%zu first=%s keys=", lineno, count,
                        found ? std::to_string(first.link.target).c_str() : "none");
            for (size_t i = 0; i < n; ++i) {
                realm_value_t v{};
                check(realm_results_get(res, i, &v), "realm_results_get");
                std::printf(i ? ",%lld" : "%lld", (long long)v.link.target);
            }
            std::printf("\n");
            realm_release(res);
            realm_release(q);
        }
        else {
            fail("unknown verb '" + verb + "' at line " + std::to_string(lineno));
        }
    }

    check(!in_write, "trace ended inside a write transaction");
}

// ---------------------------------------------------------------------------
// --open mode: open an existing (usually legacy) realm without a declared schema
// and print a fingerprint of what was found.
//
// Legacy files need a file-format upgrade, which happens in place on open. That
// makes this a stronger check than it first appears: format-compat runs it on two
// copies of the same fixture, one per stack, and byte-compares the *upgraded*
// files. A port that reads old formats but rewrites them differently fails here
// and nowhere else.
// ---------------------------------------------------------------------------
int open_existing(const std::string& path)
{
    realm_config_t* config = realm_config_new();
    if (!config)
        fail("realm_config_new");
    realm_config_set_path(config, path.c_str());
    realm_config_set_schema_mode(config, RLM_SCHEMA_MODE_ADDITIVE_DISCOVERED);
    realm_config_set_automatic_change_notifications(config, false);
    realm_config_set_cached(config, false);
    set_inert_scheduler(config);

    realm_t* realm = realm_open(config);
    realm_release(config);
    if (!realm)
        fail("realm_open (existing " + path + ")");

    std::printf("schema_version=%llu\n", (unsigned long long)realm_get_schema_version(realm));

    const size_t n = realm_get_num_classes(realm);
    std::printf("num_classes=%zu\n", n);

    std::vector<realm_class_key_t> keys(n);
    size_t got = 0;
    check(realm_get_class_keys(realm, keys.data(), n, &got), "realm_get_class_keys");

    // Sorted by name so the fingerprint does not depend on class-key assignment
    // order, which is an implementation detail rather than a format guarantee.
    std::vector<std::string> lines;
    for (size_t i = 0; i < got; ++i) {
        realm_class_info_t info{};
        check(realm_get_class(realm, keys[i], &info), "realm_get_class");
        size_t count = 0;
        check(realm_get_num_objects(realm, keys[i], &count), "realm_get_num_objects");
        lines.push_back(std::string("class ") + info.name + " properties=" + std::to_string(info.num_properties) +
                        " objects=" + std::to_string(count));
    }
    std::sort(lines.begin(), lines.end());
    for (const auto& l : lines)
        std::printf("%s\n", l.c_str());

    check(realm_close(realm), "realm_close");
    realm_release(realm);
    return 0;
}

struct Directives {
    bool rich = false;
    bool compact = true;
};

// Directives must precede the first `begin`, so the schema is known before open.
Directives scan_directives(std::istream& in)
{
    Directives d;
    std::string line;
    int lineno = 0;
    while (std::getline(in, line)) {
        ++lineno;
        strip_comment(line);
        std::istringstream ls(line);
        std::string verb;
        if (!(ls >> verb))
            continue;
        if (verb == "schema") {
            std::string which;
            if (!(ls >> which) || which != "rich")
                fail("unknown schema at line " + std::to_string(lineno));
            d.rich = true;
        }
        else if (verb == "nocompact") {
            d.compact = false;
        }
        else {
            break; // first real verb: directives are over
        }
    }
    return d;
}

} // namespace

int main(int argc, char** argv)
{
    if (argc == 3 && std::strcmp(argv[1], "--open") == 0)
        return open_existing(argv[2]);

    if (argc != 3) {
        std::fprintf(stderr, "usage: trace_runner <trace-file> <output.realm>\n"
                             "       trace_runner --open <existing.realm>\n");
        return 2;
    }
    const std::string trace_path = argv[1];
    const std::string out_path = argv[2];

    // realm's default logger writes compaction timings to stderr. Timings vary per
    // run, so leaving it on makes every diff of captured output look like a failure.
    realm_set_log_level(RLM_LOG_LEVEL_OFF);

#ifdef HARNESS_HYBRID
    // stderr, never stdout: format-compat diffs stdout between the two stacks, and
    // this line exists only in the hybrid.
    std::fprintf(stderr, "harness: rust units ported = %u\n", realm_rs_units_ported());
#endif

    // Start from a clean file every run; a stale file would make byte-comparison
    // depend on run order.
    realm_delete_files(out_path.c_str(), nullptr);

    std::ifstream trace(trace_path);
    if (!trace)
        fail("cannot open trace " + trace_path);

    const Directives dir = scan_directives(trace);
    trace.clear();
    trace.seekg(0);

    Handles h = open_realm(out_path, dir.rich);
    run_trace(h, trace);

    // Compact before closing so the file has no allocator slack whose size depends
    // on transient allocation order rather than on the committed data -- unless the
    // trace asks to keep that state, in which case it is part of what is compared.
    if (dir.compact)
        check(realm_compact(h.realm, nullptr), "realm_compact");
    check(realm_close(h.realm), "realm_close");
    realm_release(h.realm);
    return 0;
}
