// unwind_probe — C++ exceptions must cross Rust frames in the hybrid.
//
// Ported units call C++ that can throw (operator new, stream members,
// callbacks) and some throw C++ exceptions themselves. If the Rust crate were
// built with panic = "abort", any such exception would abort the process at
// the first Rust frame instead of reaching the C++ handler. No trace can see
// this: the trace runner never catches. This probe links the Rust crate ahead
// of librealm.a exactly as the hybrid does and checks each path end to end.
//
// It also checks util::format's output for each Printable kind, which the
// traces cannot see either (the strings never reach the .realm file).
#include <cstdio>
#include <cstring>
#include <stdexcept>
#include <string>
#include <sstream>
#include <iostream>
#define private public
#include <realm/impl/transact_log.hpp>
#include <realm/query_value.hpp>
#include <realm/util/to_string.hpp>
#include <realm/exceptions.hpp>
#include <realm/string_data.hpp>
#undef private

extern "C" unsigned realm_rs_units_ported();

namespace {
int failures = 0;

void check(bool ok, const char* what)
{
    std::printf("  %s %s\n", ok ? "ok  " : "FAIL", what);
    if (!ok)
        ++failures;
}

struct Thrower {};
std::ostream& operator<<(std::ostream& os, const Thrower&)
{
    os << std::string(300, 'x'); // grow the stream's heap buffer first
    throw std::runtime_error("from callback");
}
} // namespace

int main()
{
    using namespace realm;
    // Prove we are running against the Rust units, not the C++ fallback.
    check(realm_rs_units_ported() > 0, "Rust crate is linked");

    check(util::format("a%1b%2c%3d%4e%%f", 7, -3, true, "s") == "a7b-3ctruedse%f", "format: int, bool, string, %%");
    check(util::format("%1", StringData()) == "<null>", "format: null StringData");
    check(util::format("%1", StringData("q\"x", 3)) == "q\"x", "format: StringData unquoted");
    check(util::Printable(StringData("q\"x", 3)).str() == "\"q\\\"x\"", "Printable::str quotes and escapes");
    {
        std::ostringstream os;
        util::Printable::print_all(os, {1, "two"}, true);
        check(os.str() == " [1, \"two\"]", "print_all with quotes");
    }

    bool caught = false;
    try {
        Thrower t;
        (void)util::format("%1", t);
    }
    catch (const std::runtime_error& e) {
        caught = std::strcmp(e.what(), "from callback") == 0;
    }
    check(caught, "callback exception crosses util::format (Rust) to the C++ caller");

    caught = false;
    try {
        _impl::TransactLogParser parser;
        parser.parser_error();
    }
    catch (const Exception& e) {
        caught = e.code() == ErrorCodes::BadChangeset && e.reason() == "Bad transaction log";
    }
    check(caught, "Exception thrown by Rust (TransactLogParser::parser_error) is caught");

    caught = false;
    try {
        TypeOfValue v(std::string_view("no-such-type"));
        (void)v;
    }
    catch (const query_parser::InvalidQueryArgError& e) {
        caught = e.code() == ErrorCodes::InvalidQueryArg;
    }
    check(caught, "InvalidQueryArgError thrown by Rust (TypeOfValue) is caught");

    if (failures) {
        std::printf("unwind-check: %d failure(s)\n", failures);
        return 1;
    }
    return 0;
}
