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
#define protected public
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
#include <realm/util/thread.hpp>
#include <realm/util/interprocess_condvar.hpp>
#include <realm/util/interprocess_mutex.hpp>
#include <realm/decimal128.hpp>
#include <cmath>
#include <vector>
#include <limits>
#include <atomic>
#include <ctime>
#include <realm/util/backtrace.hpp>
#include <csignal>
#include <thread>
#include <typeinfo>
#include <sys/wait.h>
#include <unistd.h>
#undef private
#undef protected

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
    // typeid names the concrete type thrown, not just the handler's.
    catch (const realm::Exception& e) {
        std::printf("  %s: %s code=%d what=\"%s\"\n", what, typeid(e).name(), int(e.code()), e.what());
    }
    catch (const std::system_error& e) {
        std::printf("  %s: %s code=%d cat=%s what=\"%s\"\n", what, typeid(e).name(), e.code().value(),
                    e.code().category().name(), e.what());
    }
    catch (const std::exception& e) {
        // An ExceptionWithBacktrace's what() appends a backtrace, whose
        // addresses differ between the stacks: print message() instead.
        if (auto b = dynamic_cast<const realm::util::detail::ExceptionWithBacktraceBase*>(&e))
            std::printf("  %s: %s with backtrace, message=\"%s\"\n", what, typeid(e).name(), b->message());
        else
            std::printf("  %s: %s what=\"%s\"\n", what, typeid(e).name(), e.what());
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
// Run f in a child process and print the first line it writes to stderr and
// how it ended. util::terminate prints "<file>:<line>: <version> <message>"
// first; the backtrace after it differs between the stacks and is dropped.
template <class F>
void report_terminate(const char* what, F&& f)
{
    std::fflush(stdout);
    int fds[2];
    if (pipe(fds) != 0) {
        check(false, "pipe");
        return;
    }
    pid_t pid = fork();
    if (pid == 0) {
        dup2(fds[1], 2);
        close(fds[0]);
        f();
        _exit(0);
    }
    close(fds[1]);
    std::string out;
    char buf[4096];
    ssize_t n;
    while ((n = read(fds[0], buf, sizeof buf)) > 0)
        out.append(buf, size_t(n));
    close(fds[0]);
    int status = 0;
    waitpid(pid, &status, 0);
    std::string first = out.substr(0, out.find('\n'));
    std::printf("  %s: %s | %s\n", what, first.c_str(),
                WIFSIGNALED(status) ? (WTERMSIG(status) == SIGABRT ? "SIGABRT" : "other signal") : "exited");
}

// util/thread.cpp: robust-mutex recovery, the throw sites, and every
// REALM_TERMINATE.
void thread_errors()
{
    using namespace realm::util;
    std::string name = "unchanged";
    Thread::set_name("unwind-probe-thread-name");
    bool got = Thread::get_name(name);
    std::printf("  Thread::get_name: %d \"%s\"\n", int(got), name.c_str());

    // A robust mutex whose owner dies: EOWNERDEAD, recovered.
    auto* m1 = new RobustMutex; // leaked: destroying a mutex in odd states may terminate
    std::thread([&] { std::printf("  owner lock: %d\n", int(m1->low_level_lock())); }).join();
    std::printf("  is_valid after owner death: %d\n", int(m1->is_valid()));
    std::printf("  try_low_level_lock after owner death: %d\n", m1->try_low_level_lock());
    m1->mark_as_consistent();
    std::printf("  try_low_level_lock while held: %d\n", m1->try_low_level_lock());
    m1->unlock();
    std::printf("  low_level_lock after recovery: %d\n", int(m1->low_level_lock()));
    m1->unlock();
    std::printf("  is_valid after recovery: %d\n", int(m1->is_valid()));

    // is_valid() above took the dead owner's lock (the upstream FIXME); a
    // fresh orphan reports EOWNERDEAD through try_low_level_lock.
    auto* m3 = new RobustMutex;
    std::thread([&] { m3->low_level_lock(); }).join();
    std::printf("  try_low_level_lock after owner death: %d\n", m3->try_low_level_lock());
    m3->mark_as_consistent();
    m3->unlock();

    // Owner dies and the next owner unlocks without recovering: unrecoverable.
    auto* m2 = new RobustMutex;
    std::thread([&] { m2->low_level_lock(); }).join();
    std::printf("  low_level_lock after owner death: %d\n", int(m2->low_level_lock()));
    m2->unlock();
    report("low_level_lock unrecoverable", [&] { m2->low_level_lock(); });
    report("try_low_level_lock unrecoverable", [&] { m2->try_low_level_lock(); });
    std::printf("  is_valid unrecoverable: %d\n", int(m2->is_valid()));

    auto* cv = new CondVar(CondVar::process_shared_tag());
    report("handle_wait_error EOWNERDEAD", [&] { cv->handle_wait_error(EOWNERDEAD); });
    report("handle_wait_error ENOTRECOVERABLE", [&] { cv->handle_wait_error(ENOTRECOVERABLE); });
    delete cv;
    {
        Mutex shared(Mutex::process_shared_tag{});
        shared.lock();
        std::printf("  process-shared mutex try_lock while held: %d\n", int(shared.try_lock()));
        shared.unlock();
    }

    report("Mutex::init_failed ENOMEM", [] { Mutex::init_failed(ENOMEM); });
    report("Mutex::init_failed EAGAIN", [] { Mutex::init_failed(EAGAIN); });
    report("Mutex::attr_init_failed ENOMEM", [] { Mutex::attr_init_failed(ENOMEM); });
    report("Mutex::attr_init_failed EINVAL", [] { Mutex::attr_init_failed(EINVAL); });
    report("CondVar::init_failed ENOMEM", [] { CondVar::init_failed(ENOMEM); });
    report("CondVar::init_failed EBUSY", [] { CondVar::init_failed(EBUSY); });
    report("CondVar::attr_init_failed ENOMEM", [] { CondVar::attr_init_failed(ENOMEM); });
    report("CondVar::attr_init_failed EINVAL", [] { CondVar::attr_init_failed(EINVAL); });
    // util::bad_alloc also caught as std::bad_alloc, and destroyed by the runtime.
    bool caught = false;
    try {
        Mutex::init_failed(ENOMEM);
    }
    catch (const std::bad_alloc&) {
        caught = true;
    }
    check(caught, "util::bad_alloc thrown by Rust is caught as std::bad_alloc");

    report_terminate("Mutex::destroy_failed EBUSY", [] { Mutex::destroy_failed(EBUSY); });
    report_terminate("Mutex::destroy_failed EINVAL", [] { Mutex::destroy_failed(EINVAL); });
    report_terminate("Mutex::lock_failed EDEADLK", [] { Mutex::lock_failed(EDEADLK); });
    report_terminate("Mutex::lock_failed EINVAL", [] { Mutex::lock_failed(EINVAL); });
    report_terminate("Mutex::lock_failed EAGAIN", [] { Mutex::lock_failed(EAGAIN); });
    report_terminate("Mutex::lock_failed EPERM", [] { Mutex::lock_failed(EPERM); });
    report_terminate("CondVar::destroy_failed EBUSY", [] { CondVar::destroy_failed(EBUSY); });
    report_terminate("CondVar::destroy_failed EINVAL", [] { CondVar::destroy_failed(EINVAL); });
    report_terminate("handle_wait_error EINVAL", [] { CondVar* c = nullptr; c->handle_wait_error(EINVAL); });
    report_terminate("handle_wait_error EPERM", [] { CondVar* c = nullptr; c->handle_wait_error(EPERM); });
    report_terminate("handle_wait_error EIO", [] { CondVar* c = nullptr; c->handle_wait_error(EIO); });
}
// util/interprocess_condvar.cpp (no emulation on Linux): a process-shared
// CondVar driven through InterprocessCondVar, as DB drives it.
void interprocess_condvar_checks()
{
    using namespace realm::util;
    auto* shared_mutex = new RobustMutex;
    auto* shared_cv = static_cast<CondVar*>(::operator new(sizeof(CondVar)));
    InterprocessCondVar::init_shared_part(*shared_cv);
    InterprocessMutex m;
    m.set_shared_part(*shared_mutex, "", "probe");
    InterprocessCondVar cv;
    check(cv.m_shared_part == nullptr, "InterprocessCondVar starts detached");
    cv.set_shared_part(*shared_cv, "base", "name", "tmp");
    check(cv.m_shared_part == shared_cv, "set_shared_part attaches");

    m.lock();
    timespec past{1, 0}; // long expired: ETIMEDOUT
    cv.wait(m, &past);
    std::printf("  wait with an expired deadline returned, mutex held: %d\n", int(shared_mutex->try_low_level_lock()));
    m.unlock();

    std::atomic<int> stage{0};
    std::thread waiter([&] {
        m.lock();
        stage = 1;
        while (stage == 1)
            cv.wait(m, nullptr);
        m.unlock();
    });
    while (stage.load() != 1)
        std::this_thread::yield();
    m.lock(); // the waiter is inside wait() and has released the mutex
    stage = 2;
    cv.notify_all();
    m.unlock();
    waiter.join();
    std::printf("  notify_all woke the waiter: %d\n", int(stage.load()));

    cv.release_shared_part();
    cv.close();
    check(cv.m_shared_part == nullptr, "close detaches");
}
// decimal128.cpp: every member, and above all realm_binary64_to_bid128 (the
// Decimal128(double) path), which no trace reaches (traces store raw BID
// words). Large sweeps print a hash of their results; the stacks must agree.
struct Fnv {
    uint64_t h = 1469598103934665603ull;
    void add(uint64_t v)
    {
        for (int i = 0; i < 8; ++i) {
            h ^= (v >> (8 * i)) & 0xff;
            h *= 1099511628211ull;
        }
    }
    void add(const realm::Decimal128& d)
    {
        add(d.raw()->w[0]);
        add(d.raw()->w[1]);
    }
    void add(const std::string& s)
    {
        for (unsigned char c : s) {
            h ^= c;
            h *= 1099511628211ull;
        }
        add(uint64_t(s.size()));
    }
};

struct Lcg {
    uint64_t s = 0x9e3779b97f4a7c15ull;
    uint64_t next()
    {
        s = s * 6364136223846793005ull + 1442695040888963407ull;
        return s ^ (s >> 29);
    }
};

void print_dec(const char* what, const realm::Decimal128& d)
{
    std::printf("  %s: %016llx:%016llx %s\n", what, (unsigned long long)d.raw()->w[1],
                (unsigned long long)d.raw()->w[0], d.to_string().c_str());
}

void decimal128_checks()
{
    using realm::Decimal128;
    using realm::StringData;
    const double specials[] = {0.0,
                               -0.0,
                               1.0,
                               -1.0,
                               0.1,
                               0.3,
                               2.5,
                               1e-7,
                               123456789.125,
                               1e15,
                               1e16,
                               9007199254740993.0,
                               1e300,
                               -1e-300,
                               5e-324,
                               2.2250738585072014e-308,
                               2.225073858507201e-308,
                               1.7976931348623157e308,
                               std::numeric_limits<double>::infinity(),
                               -std::numeric_limits<double>::infinity(),
                               std::numeric_limits<double>::quiet_NaN(),
                               std::numeric_limits<double>::signaling_NaN(),
                               3.0517578125e-05,
                               0.0009765625};
    for (double v : specials) {
        char label[64];
        std::snprintf(label, sizeof label, "double %.17g d15", v);
        print_dec(label, Decimal128(v));
        std::snprintf(label, sizeof label, "double %.17g d7", v);
        print_dec(label, Decimal128(v, Decimal128::RoundTo::Digits7));
    }
    // Every exponent, many significands, both precisions.
    Fnv h;
    Lcg rng;
    for (int i = 0; i < 200000; ++i) {
        uint64_t bits = rng.next();
        double v;
        std::memcpy(&v, &bits, sizeof v);
        h.add(Decimal128(v));
        h.add(Decimal128(v, Decimal128::RoundTo::Digits7));
    }
    for (int e = -1074; e <= 1023; ++e) {
        for (double m : {1.0, 1.5, 1.1, 1.9999999999999998, 1.2345678901234567}) {
            double v = std::ldexp(m, e);
            h.add(Decimal128(v));
            h.add(Decimal128(-v, Decimal128::RoundTo::Digits7));
        }
    }
    for (int i = -400; i <= 400; ++i) {
        h.add(Decimal128(std::pow(10.0, i)));
        h.add(Decimal128(i / 7.0));
        h.add(Decimal128(float(i) / 3.0f)); // the float constructor: Digits7
    }
    std::printf("  Decimal128(double) sweep hash: %016llx\n", (unsigned long long)h.h);

    // Integer and BID constructors.
    print_dec("int64 min", Decimal128(std::numeric_limits<int64_t>::min()));
    print_dec("int64 -5", Decimal128(int64_t(-5)));
    print_dec("int 42", Decimal128(42));
    print_dec("default", Decimal128());
    print_dec("uint64 max", Decimal128(std::numeric_limits<uint64_t>::max()));
    print_dec("null", Decimal128(realm::null()));
    print_dec("bid32 null", Decimal128(Decimal128::Bid32(0x7c0000aa)));
    print_dec("bid32 1.5", Decimal128(Decimal128::Bid32(0x3080000f)));
    print_dec("bid64 null", Decimal128(Decimal128::Bid64(0x7c000000000000aaull)));
    print_dec("bid64 -7", Decimal128(Decimal128::Bid64(0xb1c0000000000007ull)));
    print_dec("parts", Decimal128(Decimal128::Bid128{{12345, 0}}, -3, true));
    print_dec("nan(17)", Decimal128::nan("17"));

    // Strings.
    Fnv hs;
    const char* strs[] = {"0", "-0", "1.5", "1E+10", "-123.456e-7", "NaN", "-Inf", "inf", "abc", "",
                          "12345678901234567890123456789012345", "0.000000000000000000000000000000001",
                          "9.999999999999999999999999999999999E6144", "1e-6200", "+3.", ".5"};
    for (const char* t : strs) {
        Decimal128 d{StringData(t)};
        char label[96];
        std::snprintf(label, sizeof label, "string \"%s\" valid=%d", t, int(Decimal128::is_valid_str(StringData(t))));
        print_dec(label, d);
        hs.add(d.to_string());
    }

    // Arithmetic, comparison, narrowing, to_int, to_string over a value grid.
    std::vector<Decimal128> vals = {Decimal128(0),
                                    Decimal128(1),
                                    Decimal128(-1),
                                    Decimal128(0.1),
                                    Decimal128(1e20),
                                    Decimal128(-3.75),
                                    Decimal128(realm::null()),
                                    Decimal128::nan("1"),
                                    Decimal128::nan("2"),
                                    Decimal128(StringData("Inf")),
                                    Decimal128(StringData("1E-6176")),
                                    Decimal128(StringData("12345678901234567890123456789012")),
                                    Decimal128(Decimal128::Bid128{{0, 1}}, 5, false),
                                    Decimal128(int64_t(9223372036854775807))};
    Fnv ha;
    for (auto& a : vals) {
        for (auto& b : vals) {
            ha.add(uint64_t(a == b) | uint64_t(a != b) << 1 | uint64_t(a < b) << 2 | uint64_t(a > b) << 3 |
                   uint64_t(a <= b) << 4 | uint64_t(a >= b) << 5);
            ha.add(uint64_t(int64_t(a.compare(b))));
            ha.add(a * b);
            ha.add(a / b);
            Decimal128 s = a;
            s += b;
            ha.add(s);
            s = a;
            s -= b;
            ha.add(s);
        }
        ha.add(a * int64_t(-3));
        ha.add(a * size_t(7));
        ha.add(a * 11);
        ha.add(a / int64_t(-3));
        ha.add(a / size_t(7));
        ha.add(a / 11);
        int64_t iv = 0;
        ha.add(uint64_t(a.to_int(iv)));
        ha.add(uint64_t(iv));
        auto b32 = a.to_bid32();
        ha.add(b32 ? uint64_t(b32->u) : 0xdeadull);
        auto b64 = a.to_bid64();
        ha.add(b64 ? b64->w : 0xdeadull);
        Decimal128::Bid128 c;
        int ex;
        bool sg;
        a.unpack(c, ex, sg);
        ha.add(c.w[0]);
        ha.add(c.w[1]);
        ha.add(uint64_t(int64_t(ex)));
        ha.add(uint64_t(sg));
        ha.add(uint64_t(a.is_null()) | uint64_t(a.is_nan()) << 1);
        ha.add(a.to_string());
        std::printf("  value %s: to_bid32=%s to_bid64=%s\n", a.to_string().c_str(), b32 ? "yes" : "no",
                    b64 ? "yes" : "no");
    }
    std::printf("  Decimal128 strings hash: %016llx, operations hash: %016llx\n", (unsigned long long)hs.h,
                (unsigned long long)ha.h);

    // Bid32 equality across exponents.
    Fnv hb;
    Lcg r2;
    for (int i = 0; i < 100000; ++i) {
        uint32_t x = uint32_t(r2.next());
        uint32_t y = (i % 3 == 0) ? x : uint32_t(r2.next());
        if (i % 5 == 0)
            y = (x & 0x807fffff) | ((((x >> 23) & 0xff) + 1) << 23);
        hb.add(uint64_t(Decimal128::Bid32(x) == Decimal128::Bid32(y)));
    }
    std::printf("  Bid32 == hash: %016llx, 1.0 vs 10E-1: %d\n", (unsigned long long)hb.h,
                int(Decimal128::Bid32(0x32800001) == Decimal128::Bid32(0x3200000a)));
    // Value-equal pairs whose exponents differ by 0..8 (the limit is 6 digits of rescale).
    std::printf("  Bid32 == by exponent gap:");
    for (uint32_t gap = 0; gap <= 8; ++gap) {
        uint32_t sig = 1, scaled = 1;
        for (uint32_t k = 0; k < gap; ++k)
            scaled *= 10;
        uint32_t big = 0x32800000 | sig;                        // 1 * 10^0
        uint32_t small = ((0x65u - gap) << 23) | (scaled & 0x7fffff); // 10^gap * 10^-gap
        std::printf(" %u:%d", gap, int(Decimal128::Bid32(big) == Decimal128::Bid32(small)));
    }
    std::printf("\n");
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
    thread_errors();
    interprocess_condvar_checks();
    decimal128_checks();

    if (failures) {
        std::printf("unwind-check: %d failure(s)\n", failures);
        return 1;
    }
    return 0;
}
