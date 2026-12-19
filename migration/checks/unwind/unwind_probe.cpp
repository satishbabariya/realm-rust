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
//
// The probe is built twice, against the oracle and against the hybrid, and
// `make unwind-check` requires the two outputs to be identical. Lines that
// print an exception's type and what() make the error paths of ported units
// differential too: the text must match the C++ byte for byte.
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
#include <realm/util/file_mapper.hpp>
#include <realm/util/encrypted_file_mapping.hpp>
#include <cerrno>
#include <sys/mman.h>
#include <system_error>
#undef private

extern "C" unsigned realm_rs_units_ported() __attribute__((weak));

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
template <class F>
void report(const char* what, F&& f)
{
    try {
        f();
        std::printf("  %s: no exception\n", what);
    }
    catch (const realm::Exception& e) {
        std::printf("  %s: realm::Exception code=%d what=\"%s\"\n", what, int(e.code()), e.what());
    }
    catch (const std::system_error& e) {
        std::printf("  %s: std::system_error code=%d cat=%s what=\"%s\"\n", what, e.code().value(),
                    e.code().category().name(), e.what());
    }
    catch (const std::exception& e) {
        std::printf("  %s: std::exception what=\"%s\"\n", what, e.what());
    }
}

// util/file_mapper.cpp: every throw site that can be provoked from here.
void file_mapper_errors()
{
    using namespace realm::util;
    std::printf("  round_up_to_page_size: %zu %zu %zu\n", round_up_to_page_size(0), round_up_to_page_size(1),
                round_up_to_page_size(page_size() + 1));
    report("mmap bad fd", [] {
        FileAttributes fa{-1, File::access_ReadWrite, nullptr};
        std::unique_ptr<EncryptedFileMapping> m;
        realm::util::mmap(fa, 4096, 8192, m);
    });
    report("mmap_anon huge", [] {
        mmap_anon(size_t(1) << 62);
    });
    report("munmap size 0", [] {
        void* p = mmap_anon(page_size());
        realm::util::munmap(p, 0);
    });
    report("msync unmapped", [] {
        void* p = mmap_anon(page_size());
        realm::util::munmap(p, page_size());
        realm::util::msync(-1, p, page_size());
    });
    report("mmap_fixed bad fd", [] {
        void* p = mmap_anon(page_size());
        void* r = mmap_fixed(-1, p, page_size(), File::access_ReadOnly, 0);
        std::printf("  mmap_fixed bad fd returned MAP_FAILED: %s\n", r == MAP_FAILED ? "yes" : "no");
    });
}
} // namespace

int main()
{
    using namespace realm;
    // Which stack this is goes to stderr: stdout must match between the two.
    std::fprintf(stderr, "unwind_probe: %s\n", realm_rs_units_ported ? "hybrid" : "oracle");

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

    file_mapper_errors();

    if (failures) {
        std::printf("unwind-check: %d failure(s)\n", failures);
        return 1;
    }
    return 0;
}
