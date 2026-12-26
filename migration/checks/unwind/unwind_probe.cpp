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
#include <cctype>
#include <cstring>
#include <cstdlib>
#include <set>
#include <map>
#include <stdexcept>
#include <string>
#include <sstream>
#include <regex>
#include <filesystem>
#include <iostream>
#include <sys/personality.h>
#include <sys/wait.h>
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
#include <realm/mixed.hpp>
#include <realm/group.hpp>
#include <realm/table.hpp>
#include <realm/obj.hpp>
#include <realm/query.hpp>
#include <realm/query_engine.hpp>
#include <realm/table_view.hpp>
#include <realm/replication.hpp>
#include <realm/history.hpp>
#include <realm/db_options.hpp>
#include <realm/util/time.hpp>
#include <realm/util/demangle.hpp>
#include <realm/util/basic_system_errors.hpp>
#include <realm/util/memory_stream.hpp>
#include <realm/util/fifo_helper.hpp>
#include <realm/tokenizer.hpp>
#include <realm/util/platform_info.hpp>
#include <sys/utsname.h>
#include <realm/util/enum.hpp>
#include <functional>
#include <realm/util/json_parser.hpp>
#include <realm/util/bson/regular_expression.hpp>
#include <realm/util/bson/bson.hpp>
#include <iomanip>
#include <realm/impl/simulated_failure.hpp>
#include <realm/util/timestamp_formatter.hpp>
#include <realm/util/uri.hpp>
#include <realm/util/load_file.hpp>
#include <realm/util/timestamp_logger.hpp>
#include <realm/chunked_binary.hpp>
#include <realm/util/file.hpp>
#include <sys/file.h>
#include <fcntl.h>
#include <realm/util/buffer_stream.hpp>
#include <dirent.h>
#include <utime.h>
#include <sys/stat.h>
#include <fstream>
#include <malloc.h>
#include <realm/list.hpp>
#include <realm/set.hpp>
#include <realm/dictionary.hpp>
#include <realm/table_view.hpp>
#include <realm/version.hpp>
#include <realm/util/misc_ext_errors.hpp>
#include <realm/util/misc_errors.hpp>
#include <realm/util/compression.hpp>
#include <realm/util/input_stream.hpp>
#include <zlib.h>
#include <realm/util/random.hpp>
#include <realm/util/resource_limits.hpp>
#include <realm/util/cli_args.hpp>
#include <sys/resource.h>
#include <chrono>
#include <random>
#include <realm/list.hpp>
#include <realm/sort_descriptor.hpp>
#include <algorithm>
#include <cmath>
#include <vector>
#include <limits>
#include <atomic>
#include <ctime>
#include <realm/util/backtrace.hpp>
#include <realm/util/logger.hpp>
#include <realm/util/sha_crypto.hpp>
#include <realm/column_binary.hpp>
#include <realm/global_key.hpp>
#include <locale>
#include <iterator>
#include <openssl/evp.h>
#include <dlfcn.h>
#include <typeinfo>
#include <cxxabi.h>
#include <csignal>
#include <thread>
#include <typeinfo>
#include <sys/wait.h>
#include <unistd.h>
#undef private
#undef protected
// db.hpp redeclares a nested struct with different access: not opened up.
#include <realm/db.hpp>
#include <realm/transaction.hpp>
#include <realm/list.hpp>
#include <realm/set.hpp>
#include <realm/dictionary.hpp>
#include <realm/query_expression.hpp>
#include <realm/util/serializer.hpp>
#include <realm/geospatial.hpp>
#include <realm/impl/copy_replication.hpp>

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

// Mixed: every out-of-line member over a value grid covering each type, the
// numeric edge cases (NaNs, +-0, 2^53, int32 bounds) and short/long strings.
std::string dump(const realm::Mixed& m)
{
    using namespace realm;
    char b[96];
    if (m.m_type == 0)
        return "null";
    std::snprintf(b, sizeof b, "t%u:", m.m_type);
    std::string s = b;
    switch (m.get_type()) {
        case type_String:
        case type_Binary:
            s += std::string(m.string_val.data(), m.string_val.size());
            s += "/" + std::to_string(m.string_val.size());
            break;
        case type_Float: {
            uint32_t u;
            std::memcpy(&u, &m.float_val, 4);
            std::snprintf(b, sizeof b, "%08x", u);
            s += b;
            break;
        }
        case type_Bool:
            s += m.bool_val ? "1" : "0";
            break;
        case type_ObjectId:
            for (int i = 0; i < 12; ++i) {
                std::snprintf(b, sizeof b, "%02x", ((const unsigned char*)&m.id_val)[i]);
                s += b;
            }
            break;
        case type_Timestamp:
            std::snprintf(b, sizeof b, "%lld.%d", (long long)m.date_val.get_seconds(), m.date_val.get_nanoseconds());
            s += b;
            break;
        case type_TypedLink:
            std::snprintf(b, sizeof b, "%u/%lld", m.link_val.get_table_key().value,
                          (long long)m.link_val.get_obj_key().value);
            s += b;
            break;
        default: {
            uint64_t w[2];
            std::memcpy(w, &m.int_val, 16);
            if (m.get_type() == type_Int || m.get_type() == type_Double || m.get_type() == type_Link ||
                m.get_type() == type_TypeOfValue || m.get_type() >= type_List)
                w[1] = 0; // only 8 bytes are set
            std::snprintf(b, sizeof b, "%016llx:%016llx", (unsigned long long)w[1], (unsigned long long)w[0]);
            s += b;
        }
    }
    return s;
}

std::vector<realm::Mixed> mixed_values(std::vector<std::string>& keep)
{
    using namespace realm;
    std::vector<Mixed> v;
    v.push_back(Mixed());
    for (int64_t i : {int64_t(0), int64_t(1), int64_t(-1), int64_t(7), int64_t(1) << 53, (int64_t(1) << 53) + 1,
                      -(int64_t(1) << 53) - 1, std::numeric_limits<int64_t>::min(),
                      std::numeric_limits<int64_t>::max(), int64_t(2147483647), int64_t(-2147483648LL),
                      int64_t(1) << 40})
        v.push_back(Mixed(i));
    v.push_back(Mixed(true));
    v.push_back(Mixed(false));
    auto fbits = [](uint32_t u) { float f; std::memcpy(&f, &u, 4); return f; };
    auto dbits = [](uint64_t u) { double d; std::memcpy(&d, &u, 8); return d; };
    for (float f : {0.0f, -0.0f, 1.5f, -2.0f, 3e9f, 2147483648.0f, -2147483648.0f, 1e20f, 0.1f,
                    std::numeric_limits<float>::infinity(), -std::numeric_limits<float>::infinity(),
                    fbits(0x7fc00000), fbits(0xffc00001), fbits(0x7fc000aa), 16777217.0f})
        v.push_back(Mixed(f));
    for (double d : {0.0, -0.0, 1.5, -2.0, 0.1, 9007199254740993.0, 9223372036854775808.0,
                     -9223372036854775808.0, 1e300, 2147483647.0, 2147483648.0, -2147483649.0, -2147483648.5,
                     std::numeric_limits<double>::infinity(), dbits(0x7ff8000000000000ull),
                     dbits(0xfff8000000000001ull), dbits(0x7ff80000000000aaull), 4611686018427387904.5})
        v.push_back(Mixed(d));
    for (const char* t : {"", "a", "ab", "b", "abc\xff", "this string is longer than fifteen", "\x80\x01"})
        keep.push_back(t);
    keep.push_back(std::string("\0z", 2));
    for (auto& t : keep)
        v.push_back(Mixed(StringData(t)));
    for (auto& t : keep)
        v.push_back(Mixed(BinaryData(t.data(), t.size())));
    v.push_back(Mixed(Timestamp(0, 0)));
    v.push_back(Mixed(Timestamp(-5, -7)));
    v.push_back(Mixed(Timestamp(5, 999999999)));
    v.push_back(Mixed(Timestamp(5, 1)));
    v.push_back(Mixed(ObjectId("000000000000000000000000")));
    v.push_back(Mixed(ObjectId("ffeeddccbbaa998877665544")));
    v.push_back(Mixed(ObjectId("ffeeddccbbaa998877665545")));
    for (const char* d : {"0", "1", "-1", "1.5", "9007199254740993", "1E-3", "-2.5E400", "123456789012345678901234"})
        v.push_back(Mixed(Decimal128(d)));
    v.push_back(Mixed(Decimal128::nan("1")));
    v.push_back(Mixed(ObjKey(5)));
    v.push_back(Mixed(ObjKey(-3)));
    v.push_back(Mixed(ObjLink(TableKey(2), ObjKey(9))));
    v.push_back(Mixed(ObjLink(TableKey(1), ObjKey(10))));
    v.push_back(Mixed(ObjLink(TableKey(2), ObjKey(-9))));
    v.push_back(Mixed(UUID("01234567-9abc-4def-9012-3456789abcde")));
    v.push_back(Mixed(UUID("f1234567-9abc-4def-9012-3456789abcde")));
    for (int64_t a : {1, 2, 3, 6}) {
        Mixed m;
        m.m_type = int(type_TypeOfValue) + 1;
        m.int_val = a;
        v.push_back(m);
    }
    v.push_back(Mixed(0, CollectionType::List));
    v.push_back(Mixed(0, CollectionType::Set));
    v.push_back(Mixed(0, CollectionType::Dictionary));
    return v;
}

void mixed_checks()
{
    using namespace realm;
    std::printf("Mixed\n");
    std::vector<std::string> keep;
    auto vals = mixed_values(keep);
    auto is = [](const Mixed& m, DataType t) { return m.m_type == unsigned(int(t) + 1); };
    auto uncomparable = [&](const Mixed& m) { return false && is(m, type_Mixed); };
    (void)uncomparable;

    Fnv hc, ht, hx, hh, hi, ha, hs, he;
    for (size_t i = 0; i < vals.size(); ++i) {
        const Mixed& a = vals[i];
        for (size_t j = 0; j < vals.size(); ++j) {
            const Mixed& b = vals[j];
            // TypeOfValue against any other type hits the release assert (checked below).
            if (is(a, type_TypeOfValue) == is(b, type_TypeOfValue)) {
                int c = a.compare(b);
                // Binary vs Binary returns memcmp's raw result. glibc's
                // vectorised memcmp picks its code path by size, alignment
                // and page offset, and some paths return the byte
                // difference while others return -1/1, so the magnitude
                // differs between two binaries with different heap layouts
                // even on one machine (seen on CI). Only the sign is defined.
                if (is(a, type_Binary) && is(b, type_Binary))
                    c = (c > 0) - (c < 0);
                hc.add(uint64_t(int64_t(c)));
            }
            ht.add(uint64_t(Mixed::types_are_comparable(a, b)));
            // Arithmetic: the result's value bits (never pointers: string/binary give null).
            for (int op = 0; op < 4; ++op) {
                if (op == 3 && is(a, type_Int) && is(b, type_Int) && a.int_val == std::numeric_limits<int64_t>::min() &&
                    b.int_val == -1)
                    continue; // traps (idiv)
                Mixed r = op == 0 ? a + b : op == 1 ? a - b : op == 2 ? a * b : a / b;
                hx.add(dump(r));
            }
        }
        if (!is(a, type_Link) && !is(a, type_Mixed))
            hh.add(uint64_t(a.hash()));
        if (!is(a, type_Link) && !is(a, type_Set) && !is(a, type_TypeOfValue)) {
            std::array<char, 16> buf;
            buf.fill('#');
            StringData d = a.get_index_data(buf);
            hi.add(std::string(d.is_null() ? "<null>" : std::string(d.data(), d.size())));
        }
        if (a.m_type) {
            // to_string on a Binary byte >= 0x80 indexes hex_chars with a negative
            // signed char: the oracle prints bytes of the jump table linked before
            // the array, which depend on the binary's layout. Not compared.
            bool high = false;
            if (is(a, type_Binary))
                for (char c : std::string(a.binary_val.data(), a.binary_val.size()))
                    high |= c < 0;
            if (!high) {
                hs.add(a.to_string(100));
                hs.add(a.to_string(4));
                hs.add(a.to_string(0));
            }
            std::ostringstream os;
            os << a;
            hs.add(os.str());
            // export_to_type for the numeric common types of this value.
            auto t = a.get_type();
            if (t == type_Int)
                he.add(uint64_t(a.export_to_type<int64_t>()));
            float f = a.export_to_type<float>();
            uint32_t fu;
            std::memcpy(&fu, &f, 4);
            he.add(uint64_t(fu));
            double d = a.export_to_type<double>();
            uint64_t du;
            std::memcpy(&du, &d, 8);
            he.add(du);
            he.add(a.export_to_type<Decimal128>());
            StringData sd = a.export_to_type<StringData>();
            BinaryData bd = a.export_to_type<BinaryData>();
            he.add(std::string(sd.is_null() ? "<n>" : std::string(sd.data(), sd.size())));
            he.add(std::string(bd.is_null() ? "<n>" : std::string(bd.data(), bd.size())));
        }
        Decimal128 acc(0);
        bool did = a.accumulate_numeric_to(acc);
        ha.add(uint64_t(did));
        ha.add(acc);
    }
    std::printf("  values %zu compare %016llx comparable %016llx arith %016llx\n", vals.size(),
                (unsigned long long)hc.h, (unsigned long long)ht.h, (unsigned long long)hx.h);
    std::printf("  hash %016llx index %016llx text %016llx export %016llx accumulate %016llx\n",
                (unsigned long long)hh.h, (unsigned long long)hi.h, (unsigned long long)hs.h,
                (unsigned long long)he.h, (unsigned long long)ha.h);
    Fnv hd;
    for (int l = -1; l < 24; ++l)
        for (int r = -1; r < 24; ++r)
            hd.add(uint64_t(Mixed::data_types_are_comparable(DataType(l), DataType(r))));
    std::printf("  data_types_are_comparable %016llx\n", (unsigned long long)hd.h);
    // A few readable samples.
    for (size_t i : {size_t(1), size_t(5), size_t(16), size_t(27), size_t(40)})
        std::printf("  sample %zu: %s | %s\n", i, dump(vals[i]).c_str(), vals[i].to_string(100).c_str());
    std::printf("  binary text: %s\n", Mixed(BinaryData("\x00\x7f\x1a\x05", 4)).to_string(100).c_str());
    std::printf("  1 vs 1.0 %d, \"a\" vs 1 %d, nan vs -inf %d\n", Mixed(1).compare(Mixed(1.0)),
                Mixed("a").compare(Mixed(1)), Mixed(std::nan("")).compare(Mixed(-INFINITY)));

    // optional getters on null and on the matching type.
    {
        auto oi = Mixed(int64_t(-4)).get<util::Optional<int64_t>>();
        auto ob = Mixed(true).get<util::Optional<bool>>();
        auto of = Mixed(2.5f).get<util::Optional<float>>();
        auto od = Mixed(-0.25).get<util::Optional<double>>();
        auto oo = Mixed(ObjectId("ffeeddccbbaa998877665544")).get<util::Optional<ObjectId>>();
        auto ou = Mixed(UUID("01234567-9abc-4def-9012-3456789abcde")).get<util::Optional<UUID>>();
        std::printf("  optionals %lld %d %g %g %s %s\n", (long long)*oi, int(*ob), double(*of), *od,
                    oo->to_string().c_str(), ou->to_string().c_str());
        Mixed n;
        std::printf("  null optionals %d%d%d%d%d%d\n", int(bool(n.get<util::Optional<int64_t>>())),
                    int(bool(n.get<util::Optional<bool>>())), int(bool(n.get<util::Optional<float>>())),
                    int(bool(n.get<util::Optional<double>>())), int(bool(n.get<util::Optional<ObjectId>>())),
                    int(bool(n.get<util::Optional<UUID>>())));
    }
    // use_buffer: short and long strings, into empty, short and long buffers.
    for (const char* init : {"", "short", "a buffer that is already on the heap"}) {
        for (auto& t : keep) {
            for (int bin = 0; bin < 2; ++bin) {
                std::string buf = init;
                Mixed m = bin ? Mixed(BinaryData(t.data(), t.size())) : Mixed(StringData(t));
                m.use_buffer(buf);
                bool ok = buf == t && m.string_val.data() == buf.data() && m.string_val.size() == t.size();
                if (!ok)
                    std::printf("  use_buffer mismatch for '%s'\n", t.c_str());
            }
        }
        std::string buf = init;
        Mixed m(int64_t(3));
        m.use_buffer(buf);
        std::printf("  use_buffer int leaves '%s' (%s)\n", buf.c_str(), dump(m).c_str());
    }
    // Mixed(const Obj&)
    {
        Group g;
        auto t1 = g.add_table("a");
        auto t2 = g.add_table("b");
        auto o = t2->create_object();
        auto o2 = t2->create_object();
        (void)t1;
        std::printf("  Mixed(Obj) %s %s\n", dump(Mixed(o)).c_str(), dump(Mixed(o2)).c_str());
    }
    report_terminate("Mixed::hash on Link", [] { (void)realm::Mixed(realm::ObjKey(1)).hash(); });
    report_terminate("Mixed::get_index_data on Set", [] {
        std::array<char, 16> b;
        (void)realm::Mixed(0, realm::CollectionType::Set).get_index_data(b);
    });
    report_terminate("Mixed::compare TypeOfValue vs Int", [] {
        realm::Mixed a;
        a.m_type = int(realm::type_TypeOfValue) + 1;
        a.int_val = 1;
        (void)a.compare(realm::Mixed(1));
    });
    report_terminate("Mixed::compare on Mixed type", [] {
        realm::Mixed a;
        a.m_type = int(realm::type_Mixed) + 1;
        (void)a.compare(realm::Mixed(1));
    });
}
} // namespace


// history.cpp: the Replication that make_in_realm_history() builds, and the two
// header-inline Replication members whose first archive definer is history.o
// (rename_column, typed_link_change), which the traces never call. With no
// table selected and a null Table*, select_table() is a no-op, so the encoded
// bytes come from the encoder alone; 300 instructions force the stream buffer
// to grow several times.
void history_checks()
{
    using namespace realm;
    std::printf("history\n");
    auto repl = make_in_realm_history();
    std::printf("type %d schema %d upgradable %d\n", int(repl->get_history_type()),
                repl->get_history_schema_version(), int(repl->is_upgradable_history_schema(0)));
    repl->upgrade_history_schema(0);
    auto* hw = repl->_get_history_write();
    std::printf("history_write at +%td\n", reinterpret_cast<char*>(hw) - reinterpret_cast<char*>(repl.get()));
    std::printf("selected_obj %lld coll_table %u coll_obj %lld\n", (long long)repl->m_selected_obj.value,
                repl->m_selected_collection.table_key.value, (long long)repl->m_selected_collection.object_key.value);
    {
        auto hr = repl->_create_history_read();
        std::printf("history_read no_pending %d\n", int(hr->no_pending_local_changes(0)));
        hr->verify();
    }
    const int64_t keys[] = {0, 1, 63, 64, -1, -64, -65, 8191, 8192, int64_t(1) << 40, -(int64_t(1) << 62),
                            std::numeric_limits<int64_t>::max(), std::numeric_limits<int64_t>::min()};
    const uint32_t tks[] = {0, 1, 63, 64, 0x7fffffff, 0xffffffff};
    // Called through volatile pointers-to-member: a plain repl->f() lets GCC
    // speculatively devirtualise to (and inline) the probe's own copy of the
    // header-inline member, which would never run the vtable's function.
    void (Replication::*volatile rename)(const Table*, ColKey, StringData) = &Replication::rename_column;
    void (Replication::*volatile typed)(const Table*, ColKey, TableKey) = &Replication::typed_link_change;
    for (int i = 0; i < 300; ++i) {
        ColKey ck(keys[i % 13]);
        if (i % 2)
            (repl.get()->*rename)(nullptr, ck, StringData("ignored"));
        else
            (repl.get()->*typed)(nullptr, ck, TableKey(tks[(i / 2) % 6]));
    }
    const char* b = repl->m_stream.get_data();
    size_t n = size_t(repl->m_encoder.write_position() - b);
    Fnv h;
    for (size_t i = 0; i < n; ++i)
        h.add(uint64_t(uint8_t(b[i])));
    std::printf("encoded %zu bytes, first %02x %02x %02x, fnv %016llx\n", n, uint8_t(b[0]), uint8_t(b[1]),
                uint8_t(b[2]), (unsigned long long)h.h);
}

// backup_restore: everything runs in a fresh directory; only names relative to
// it are printed, and log lines lose their timestamp (and the age, which
// depends on the clock) so the two stacks' output can match.
static std::string g_bdir;

static void backup_list(const char* what)
{
    std::vector<std::string> names;
    if (DIR* d = opendir(g_bdir.c_str())) {
        while (dirent* e = readdir(d)) {
            std::string n = e->d_name;
            if (n == "." || n == "..")
                continue;
            struct stat st;
            std::string full = g_bdir + "/" + n;
            stat(full.c_str(), &st);
            names.push_back(n + (S_ISDIR(st.st_mode) ? "/" : "") + ":" + std::to_string(S_ISDIR(st.st_mode) ? 0 : st.st_size));
        }
        closedir(d);
    }
    std::sort(names.begin(), names.end());
    std::printf("%s:", what);
    for (auto& n : names)
        std::printf(" %s", n.c_str());
    std::printf("\n");
}

static void backup_log(const char* file)
{
    std::ifstream in(g_bdir + "/" + file);
    std::string line;
    while (std::getline(in, line)) {
        auto p = line.find(" : ");
        if (p != std::string::npos)
            line = line.substr(p + 3);
        auto a = line.find("(age ");
        if (a != std::string::npos)
            line = line.substr(0, a + 4);
        auto d = line.find(g_bdir);
        while (d != std::string::npos) {
            line.replace(d, g_bdir.size(), "<dir>");
            d = line.find(g_bdir);
        }
        std::printf("  log %s\n", line.c_str());
    }
}

static void backup_make(const char* name, size_t size, bool old)
{
    std::string full = g_bdir + "/" + name;
    {
        std::ofstream out(full, std::ios::binary);
        for (size_t i = 0; i < size; ++i)
            out.put(char('a' + i % 26));
    }
    if (old) {
        utimbuf t{1000000, 1000000};
        utime(full.c_str(), &t);
    }
}

void backup_checks()
{
    using namespace realm;
    std::printf("backup_restore\n");
    for (auto& v : BackupHandler::accepted_versions_)
        std::printf(" accepted %d", v);
    std::printf("\n");
    for (auto& v : BackupHandler::delete_versions_)
        std::printf(" delete %d/%d", v.first, v.second);
    std::printf("\n");
    for (const char* p : {"a.realm", "x/foo.realm", ".realm", "x.realm", "abc.", "abc", "a", "r.realmx", "dir/.realm.",
                          "123456789012345678901234567890.realm", "123456789012345678901234567890"})
        std::printf("prefix(%s) = %s\n", p, BackupHandler::get_prefix_from_path(p).c_str());

    char tmpl[] = "/tmp/unwind_backupXXXXXX";
    g_bdir = mkdtemp(tmpl);
    std::string path = g_bdir + "/r.realm";
    backup_make("r.realm", 100, false);
    {
        BackupHandler bh(path, BackupHandler::accepted_versions_, BackupHandler::delete_versions_);
        std::printf("prefix ok %d\n", int(bh.get_prefix() == g_bdir + "/r."));
        std::printf("accepted 24:%d 10:%d 9:%d 0:%d\n", int(bh.is_accepted_file_format(24)),
                    int(bh.is_accepted_file_format(10)), int(bh.is_accepted_file_format(9)),
                    int(bh.is_accepted_file_format(0)));
        std::printf("must_restore 0:%d 24:%d 9:%d\n", int(bh.must_restore_from_backup(0)),
                    int(bh.must_restore_from_backup(24)), int(bh.must_restore_from_backup(9)));
        bh.restore_from_backup();
        bh.backup_realm_if_needed(0, 24);
        bh.backup_realm_if_needed(24, 24);
        bh.backup_realm_if_needed(25, 24);
        backup_list("no backup");
        bh.backup_realm_if_needed(23, 24);
        backup_list("backup v23");
        bh.backup_realm_if_needed(23, 24);
        backup_list("again v23");
        std::printf("must_restore 9:%d 30:%d\n", int(bh.must_restore_from_backup(9)),
                    int(bh.must_restore_from_backup(30)));
    }
    backup_make("r.realm", 40, false);
    {
        BackupHandler bh(path, BackupHandler::accepted_versions_, BackupHandler::delete_versions_);
        bh.restore_from_backup();
        backup_list("restored");
        bh.restore_from_backup();
        backup_list("restore twice");
        backup_make("r.v22.backup.realm", 8, true);
        backup_make("r.v21.backup.realm", 9, false);
        backup_make("r.v24.backup.realm", 10, true);
        backup_make("r.v11.backup.realm", 11, true);
        std::string dir20 = g_bdir + "/r.v20.backup.realm";
        mkdir(dir20.c_str(), 0700);
        utimbuf t{1000000, 1000000};
        utime(dir20.c_str(), &t);
        bh.cleanup_backups();
        backup_list("cleaned");
        rmdir(dir20.c_str());
    }
    {
        // A missing realm: get_free_space throws (swallowed), copy throws
        // (swallowed), and the .part file is tried for removal.
        BackupHandler bh(g_bdir + "/missing.realm", {7, 6}, {{6, 0}});
        bh.backup_realm_if_needed(6, 7);
        backup_list("missing");
        std::printf("must_restore 5:%d\n", int(bh.must_restore_from_backup(5)));
        backup_make("missing.v6.backup.realm", 3, true);
        std::printf("must_restore 5:%d\n", int(bh.must_restore_from_backup(5)));
        bh.cleanup_backups();
        backup_list("missing cleaned");
    }
    {
        BackupHandler bh(g_bdir + "/e", {}, {});
        std::printf("empty prefix ok %d accepted %d must_restore %d\n", int(bh.get_prefix() == g_bdir + "/e."),
                    int(bh.is_accepted_file_format(1)), int(bh.must_restore_from_backup(1)));
        bh.restore_from_backup();
        bh.cleanup_backups();
    }
    {
        // A target inside a missing directory: the logger's file cannot be
        // opened, so ensure_logger throws out of backup_realm_if_needed.
        BackupHandler bh(g_bdir + "/nodir/x.realm", {2}, {});
        bool caught = false;
        try {
            bh.backup_realm_if_needed(1, 2);
        }
        catch (const std::exception& e) {
            caught = true;
            std::string w = e.what();
            auto d = w.find(g_bdir);
            if (d != std::string::npos)
                w.replace(d, g_bdir.size(), "<dir>");
            std::printf("nodir: %s\n", w.c_str());
        }
        std::printf("nodir caught %d\n", int(caught));
    }
    backup_log("r.realm.backup-log");
    backup_log("missing.realm.backup-log");
    for (const char* n : {"r.realm", "r.realm.backup-log", "r.v21.backup.realm", "r.v24.backup.realm",
                          "missing.realm.backup-log", "missing.v6.backup.realm", "r.v23.backup.realm",
                          "r.v22.backup.realm", "r.v11.backup.realm"})
        std::remove((g_bdir + "/" + n).c_str());
    backup_list("left");
    rmdir(g_bdir.c_str());
}

static void print_tm(const char* what, const std::tm& tm)
{
    std::printf("%s: %d-%02d-%02d %02d:%02d:%02d wday %d yday %d isdst %d gmtoff %ld zone %s\n", what,
                tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec, tm.tm_wday,
                tm.tm_yday, tm.tm_isdst, long(tm.tm_gmtoff), tm.tm_zone ? tm.tm_zone : "(null)");
}

void time_checks()
{
    using namespace realm;
    std::printf("time\n");
    // A POSIX TZ rule, so no zoneinfo database is needed.
    setenv("TZ", "EST5EDT,M3.2.0,M11.1.0", 1);
    tzset();
    const std::time_t ts[] = {0, 1, -1, 1000000000, 1710054000, 1710057600, 1730613600, 1730617200,
                              253402300799, -62135596800, std::time_t(1) << 40};
    for (std::time_t t : ts) {
        char buf[32];
        std::snprintf(buf, sizeof buf, "%lld", (long long)t);
        print_tm((std::string("gm ") + buf).c_str(), util::gmtime(t));
        print_tm((std::string("local ") + buf).c_str(), util::localtime(t));
    }
    std::printf("utc %s local %s\n", util::format_utc_time(1234567890).c_str(),
                util::format_local_time(1234567890, "%c %Z").c_str());
    for (int which = 0; which < 2; ++which) {
        const std::time_t bad = std::numeric_limits<std::time_t>::max();
        try {
            if (which)
                util::localtime(bad);
            else
                util::gmtime(bad);
            std::printf("no exception\n");
        }
        catch (const util::detail::ExceptionWithBacktraceBase& e) {
            const std::exception* se = dynamic_cast<const std::exception*>(&e);
            const std::string w = se ? se->what() : "";
            std::printf("caught as base: %s, message %s, what starts with message %d, invalid_argument %d\n",
                        typeid(e).name(), e.message(), int(w.compare(0, std::strlen(e.message()), e.message()) == 0),
                        int(dynamic_cast<const std::invalid_argument*>(&e) != nullptr));
        }
        try {
            if (which)
                util::localtime(bad);
            else
                util::gmtime(bad);
        }
        catch (const std::logic_error& e) {
            std::printf("caught as logic_error: %s\n", typeid(e).name());
        }
        try {
            if (which)
                util::localtime(bad);
            else
                util::gmtime(bad);
        }
        catch (const util::invalid_argument& e) {
            util::invalid_argument copy = e;
            // Through a volatile pointer-to-member, so the primary vtable's
            // message slot is used rather than a devirtualised inline copy.
            const char* (util::invalid_argument::*volatile pm)() const noexcept = &util::invalid_argument::message;
            std::printf("caught exact, copy message %s, virtual message %s\n", copy.message(), (e.*pm)());
        }
    }
    unsetenv("TZ");
    tzset();
}

void demangle_checks()
{
    using namespace realm;
    std::printf("demangle\n");
    const char* names[] = {"", "i", "x", "Pc", "St9bad_alloc", "_Z1fv", "_Z", "_ZZZ", "not mangled at all",
                           "_ZN5realm4util8demangleERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE",
                           "N5realm4util22ExceptionWithBacktraceISt16invalid_argumentEE", "St6vectorIiSaIiEE",
                           "_ZN1a1bEv", "_ZN2ab3cdeEv", "_ZN3abc5defghEv", "_ZN6abcdef7ghijklmEv", "123456789012345", "1234567890123456",
                           "_ZNK5realm4util6detail26ExceptionWithBacktraceBase19materialize_messageEv"};
    for (const char* n : names) {
        std::string in(n);
        std::string out = util::demangle(in);
        std::printf("[%s] -> [%s] (%zu, cap %zu)\n", n, out.c_str(), out.size(), out.capacity());
    }
    std::printf("typeid: %s\n", util::get_type_name<std::vector<std::pair<int, std::string>>>().c_str());
}

void basic_system_errors_checks()
{
    using namespace realm;
    std::printf("basic_system_errors\n");
    const std::error_category& cat = util::error::basic_system_error_category();
    std::printf("name %s, same %d, type %s\n", cat.name(), int(&cat == &util::error::basic_system_error_category()),
                typeid(cat).name());
    const int values[] = {0, EINVAL, ENOMEM, ECANCELED, EPIPE, EAGAIN, ENOENT, -1, 9999, 1 << 30};
    for (int v : values) {
        std::error_code ec = util::make_basic_system_error_code(v);
        std::string m = ec.message();
        std::error_condition cond = ec.default_error_condition();
        std::printf("%d: same cat %d, message [%s] cap %zu, cond %d same cat %d, equiv %d %d, == generic %d\n",
                    ec.value(), int(&ec.category() == &cat), m.c_str(), m.capacity(), cond.value(),
                    int(&cond.category() == &cat), int(cat.equivalent(v, cond)), int(cat.equivalent(ec, v)),
                    int(ec == std::errc::invalid_argument));
    }
    std::error_code ec = util::error::make_error_code(util::error::broken_pipe);
    std::printf("enum: %d %s\n", ec.value(), ec.category().name());
    try {
        throw std::system_error(util::error::make_error_code(util::error::no_memory), "probe");
    }
    catch (const std::system_error& e) {
        std::printf("system_error: %s\n", e.what());
    }
}

void memory_stream_checks()
{
    using namespace realm;
    std::printf("memory_stream\n");
    std::string data = std::string("ab\xff") + std::string(1, '\0') + "12 345\nline two\n-7";
    util::MemoryInputStream in;
    in.set_string(data);
    auto state = [&](const char* what) {
        std::printf("%s: tellg %lld good %d eof %d fail %d avail %lld\n", what, (long long)in.tellg(), int(in.good()),
                    int(in.eof()), int(in.fail()), (long long)in.rdbuf()->in_avail());
        in.clear();
    };
    state("start");
    std::printf("peek %d get %d get %d\n", in.peek(), in.get(), in.get());
    std::printf("get %d\n", in.get()); // 0xff
    in.putback('\xff');
    state("putback ff");
    in.get();
    in.putback('x');
    state("putback mismatch");
    in.unget();
    state("unget");
    in.seekg(0);
    state("seekg 0");
    in.unget();
    state("unget at begin");
    in.seekg(4, std::ios_base::beg);
    int a = 0, b = 0;
    in >> a >> b;
    std::printf("ints %d %d\n", a, b);
    state("after ints");
    std::string line;
    std::getline(in, line);
    std::getline(in, line);
    std::printf("line [%s]\n", line.c_str());
    in >> a;
    std::printf("int %d\n", a);
    state("at end");
    const long long offs[] = {-1, 0, 1, 3, 12, 13, 20, 22, 23, 1000, -10, -11, -21, -22, -23, -1000};
    for (int dir = 0; dir < 3; ++dir) {
        for (long long o : offs) {
            in.seekg(10);
            std::streampos p = in.rdbuf()->pubseekoff(o, std::ios_base::seekdir(dir), std::ios_base::in);
            std::printf("seekoff(%lld,%d) -> %lld, tellg %lld\n", o, dir, (long long)p, (long long)in.tellg());
        }
    }
    std::printf("out mode %lld, in|out %lld, seekpos(5,in) %lld, seekpos(5,out) %lld, seekpos(-1) %lld\n",
                (long long)in.rdbuf()->pubseekoff(0, std::ios_base::beg, std::ios_base::out),
                (long long)in.rdbuf()->pubseekoff(0, std::ios_base::beg, std::ios_base::in | std::ios_base::out),
                (long long)in.rdbuf()->pubseekpos(5, std::ios_base::in),
                (long long)in.rdbuf()->pubseekpos(5, std::ios_base::out),
                (long long)in.rdbuf()->pubseekpos(-1, std::ios_base::in));
    char buf[8];
    in.seekg(20);
    std::streamsize n = in.readsome(buf, sizeof buf);
    std::printf("readsome %lld [%.*s]\n", (long long)n, int(n), buf);
    in.set_c_string("");
    state("empty");
    std::printf("empty get %d\n", in.get());
    in.set_c_string("xyz");
    in.ignore(5);
    state("ignore past end");
}

static std::string fifo_scrub(std::string s, const std::string& dir)
{
    for (auto d = s.find(dir); d != std::string::npos; d = s.find(dir))
        s.replace(d, dir.size(), "<dir>");
    return s;
}

void fifo_checks()
{
    using namespace realm;
    std::printf("fifo_helper\n");
    char tmpl[] = "/tmp/unwind_fifoXXXXXX";
    std::string dir = mkdtemp(tmpl);
    auto kind = [&](const std::string& p) {
        struct stat st;
        if (stat(p.c_str(), &st) != 0)
            return "missing";
        return S_ISFIFO(st.st_mode) ? "fifo" : S_ISDIR(st.st_mode) ? "dir" : "other";
    };
    auto attempt = [&](const char* what, auto&& f) {
        try {
            f();
            std::printf("%s: ok\n", what);
        }
        catch (const FileAccessError& e) {
            std::printf("%s: FileAccessError code %d path %s what %s\n", what, int(e.code()),
                        fifo_scrub(std::string(e.get_path()), dir).c_str(), fifo_scrub(e.what(), dir).c_str());
        }
        catch (const SystemError& e) {
            std::printf("%s: SystemError code %d what %s\n", what, int(e.code()), fifo_scrub(e.what(), dir).c_str());
        }
    };
    std::string f1 = dir + "/a.fifo", file = dir + "/plain", missing = dir + "/nodir/x.fifo";
    { std::ofstream(file) << "x"; }
    attempt("create new", [&] { util::create_fifo(f1); });
    {
        struct stat st;
        stat(f1.c_str(), &st);
        std::printf("kind %s mode %o\n", kind(f1), unsigned(st.st_mode & 0777 & ~0022));
    }
    attempt("create existing fifo", [&] { util::create_fifo(f1); });
    attempt("create over file", [&] { util::create_fifo(file); });
    attempt("create over dir", [&] { util::create_fifo(dir); });
    attempt("create in missing dir", [&] { util::create_fifo(missing); });
    std::string f2 = dir + "/b.fifo";
    std::printf("try fallback new %d, existing %d, over file %d, missing %d\n", int(util::try_create_fifo(f2, true)),
                int(util::try_create_fifo(f2, true)), int(util::try_create_fifo(file, true)),
                int(util::try_create_fifo(missing, true)));
    attempt("try no fallback over file", [&] { std::printf("ret %d\n", int(util::try_create_fifo(file, false))); });
    attempt("try no fallback missing", [&] { std::printf("ret %d\n", int(util::try_create_fifo(missing, false))); });
    attempt("try no fallback new", [&] { std::printf("ret %d\n", int(util::try_create_fifo(dir + "/c.fifo", false))); });
    attempt("SystemError(int, sv)", [&] { throw SystemError(EACCES, "probe message"); });
    attempt("SystemError(0, empty)", [&] { throw SystemError(0, ""); });
    for (const char* n : {"/a.fifo", "/b.fifo", "/c.fifo", "/plain"})
        std::remove((dir + n).c_str());
    rmdir(dir.c_str());
}

void status_checks()
{
    using namespace realm;
    std::printf("status\n");
    const size_t lens[] = {0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 30, 100};
    for (size_t n : lens) {
        std::string r;
        for (size_t i = 0; i < n; ++i)
            r.push_back(char('a' + i % 26));
        std::string moved = r;
        if (n == 9 || n == 17)
            moved.reserve(64); // capacity above size: must travel with the pointer
        size_t cap_before = moved.capacity();
        Status s(ErrorCodes::InvalidArgument, std::move(moved));
        Status copy = s;
        std::ostringstream os;
        os << copy;
        std::printf("%zu: [%s] reason ok %d cap %zu (src cap %zu) moved-from len %zu cap %zu, code %d %s, refs %u\n", n,
                    os.str().c_str(), int(s.reason() == r), s.reason().capacity(), cap_before, moved.size(),
                    moved.capacity(), int(s.code()), std::string(s.code_string()).c_str(),
                    unsigned(s.m_error->m_refs.load()));
    }
    {
        std::ostringstream os;
        os << Status::OK();
        std::printf("ok: [%s] is_ok %d reason empty %d\n", os.str().c_str(), int(Status::OK().is_ok()),
                    int(Status::OK().reason().empty()));
    }
    {
        Status s(ErrorCodes::RuntimeError, "from const char*");
        Status s2(ErrorCodes::LogicError, std::string_view("from view"));
        std::ostringstream os;
        os << s << " / " << s2 << " / " << Status(ErrorCodes::Error(-1234), "unknown code");
        std::printf("misc: [%s]\n", os.str().c_str());
    }
    std::printf("exception status: [%s]\n", [] {
        try {
            throw RuntimeError(ErrorCodes::FileNotFound, "nope");
        }
        catch (const Exception& e) {
            std::ostringstream os;
            os << e.to_status();
            return os.str();
        }
    }().c_str());
}

// util/terminate.cpp: the whole report, in a child process. Backtrace
// frames ("<object>(<symbol>+0x..) [0x...]") differ between the stacks and
// are dropped (their presence is printed); every other byte is compared.
template <class F>
void report_terminate_full(const char* what, F&& f)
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
    std::string kept;
    size_t frames = 0;
    size_t pos = 0;
    while (pos <= out.size()) {
        size_t nl = out.find('\n', pos);
        std::string line = out.substr(pos, nl == std::string::npos ? std::string::npos : nl - pos);
        bool frame = line.find(" [0x") != std::string::npos && !line.empty() && line.back() == ']';
        if (frame)
            ++frames;
        else
            kept += line + (nl == std::string::npos ? "" : "\\n");
        if (nl == std::string::npos)
            break;
        pos = nl + 1;
    }
    std::printf("  %s: \"%s\" frames=%s | %s\n", what, kept.c_str(), frames ? "yes" : "no",
                WIFSIGNALED(status) ? (WTERMSIG(status) == SIGABRT ? "SIGABRT" : "other signal") : "exited");
}

extern "C" void please_report_this_issue_in_github_realm_realm_core_v_14_14_0();

void terminate_checks()
{
    using namespace realm;
    using util::Printable;
    std::printf("terminate:\n");
    report_terminate_full("no values", [] {
        util::terminate("plain message", "some/file.cpp", 42, {});
    });
    report_terminate_full("values", [] {
        util::terminate("with values", "f.cpp", -7, {1, "two", StringData("s\"q", 3), true});
    });
    report_terminate_full("with_info", [] {
        util::terminate_with_info("Assertion failed: a == b", "x.hpp", 123456789012, "a, b", {int64_t(-5), "x"});
    });
    report_terminate_full("with_info no values", [] {
        util::terminate_with_info("msg", "y.cpp", 0, "", {});
    });
    report_terminate_full("newline in message", [] {
        util::terminate("first\nsecond", "z.cpp", 1, {std::string("str")});
    });
    report_terminate_full("null file", [] {
        util::terminate("lost", nullptr, 5, {1});
    });
    report_terminate_full("please_report", [] {
        please_report_this_issue_in_github_realm_realm_core_v_14_14_0();
    });
}

// util/backtrace.cpp: Backtrace's copy / move / print with fixed strings,
// capture() (its frames differ between the stacks, so only their shape is
// printed), and materialize_message (what() of util::runtime_error).
namespace {
std::string bt_text(const realm::util::Backtrace& bt)
{
    std::ostringstream os;
    bt.print(os);
    return os.str() + (os.bad() ? "<bad>" : "");
}
void bt_show(const char* what, const realm::util::Backtrace& bt)
{
    std::printf("  %s: len %zu owns %d text \"", what, bt.m_len, bt.m_memory != nullptr);
    std::string t = bt_text(bt);
    for (char c : t)
        std::printf(c == '\n' ? "\\n" : "%c", c);
    std::printf("\"\n");
}
struct NullMessage : realm::util::detail::ExceptionWithBacktraceBase {
    const char* message() const noexcept override
    {
        return nullptr;
    }
};
struct FixedMessage : realm::util::detail::ExceptionWithBacktraceBase {
    const char* m;
    explicit FixedMessage(const char* s)
        : m(s)
    {
    }
    const char* message() const noexcept override
    {
        return m;
    }
};
void materialize_show(const char* what, const realm::util::detail::ExceptionWithBacktraceBase& e)
{
    const char* r = e.materialize_message();
    const char* again = e.materialize_message();
    std::string t = r ? r : "<null>";
    std::string esc;
    for (char c : t)
        esc += c == '\n' ? std::string("\\n") : std::string(1, c);
    std::printf("  %s: \"%s\" flag %d cap %zu same %d is_member %d\n", what, esc.c_str(),
                int(e.m_has_materialized_message), e.m_materialized_message.capacity(), int(r == again),
                int(r == e.m_materialized_message.c_str()));
}
} // namespace

void backtrace_checks()
{
    using realm::util::Backtrace;
    std::printf("backtrace:\n");
    static const char* fixed[] = {"frame zero", "", "frame two with a longer text", "z"};
    static const char* with_null[] = {"a", nullptr, "c"};
    Backtrace empty;
    bt_show("default", empty);
    Backtrace f(nullptr, fixed, 4);
    bt_show("fixed (borrowed)", f);
    Backtrace one(nullptr, fixed, 1);
    bt_show("one", one);
    Backtrace z(nullptr, fixed, 0);
    bt_show("zero len", z);
    {
        Backtrace c(f);
        bt_show("copy", c);
        // The copy is one block: pointers then strings.
        std::printf("  copy layout: strs==memory %d first at +%td last at +%td\n",
                    int(static_cast<const void*>(c.m_strs) == c.m_memory),
                    c.m_strs[0] - static_cast<const char*>(c.m_memory),
                    c.m_strs[3] - static_cast<const char*>(c.m_memory));
        Backtrace c0(z);
        bt_show("copy of zero len", c0);
        Backtrace m(std::move(c));
        bt_show("moved-to", m);
        bt_show("moved-from", c);
        Backtrace a(nullptr, fixed + 2, 1);
        a = m;
        bt_show("copy-assigned", a);
        a = one;
        bt_show("copy-assigned again", a);
        a = a;
        bt_show("self copy-assigned", a);
        Backtrace b;
        b = std::move(a);
        bt_show("move-assigned", b);
        bt_show("move-assigned source", a);
        Backtrace n(nullptr, with_null, 3);
        bt_show("null string", n);
    }
    {
        Backtrace cap = Backtrace::capture();
        bool all = cap.m_len > 1 && cap.m_memory != nullptr &&
                   static_cast<const void*>(cap.m_strs) == cap.m_memory;
        Backtrace copy(cap);
        std::printf("  capture: frames>1 %d owned %d copy equal %d\n", int(all), int(cap.m_memory != nullptr),
                    int(bt_text(copy) == bt_text(cap)));
    }
    for (int n : {0, 1, 2, 7, 8, 9, 20, 40}) {
        std::string m(size_t(n), 'm');
        FixedMessage e(m.c_str());
        e.m_backtrace = Backtrace(nullptr, fixed, n % 5);
        char label[32];
        std::snprintf(label, sizeof label, "materialize %d/%d", n, n % 5);
        materialize_show(label, e);
    }
    {
        FixedMessage e("prefilled");
        e.m_materialized_message.assign(100, 'p');
        e.m_backtrace = Backtrace(nullptr, fixed, 1);
        materialize_show("materialize into heap string", e);
        FixedMessage e2("prefilled long message text over thirty bytes ............");
        e2.m_materialized_message.assign(5, 'p');
        e2.m_backtrace = Backtrace(nullptr, fixed, 4);
        materialize_show("materialize long into short", e2);
        FixedMessage e3("already");
        e3.m_has_materialized_message = true;
        e3.m_materialized_message = "kept";
        materialize_show("already materialized", e3);
    }
    {
        NullMessage e;
        e.m_backtrace = Backtrace(nullptr, fixed, 2);
        materialize_show("null message", e);
        FixedMessage e2("x");
        e2.m_backtrace = Backtrace(nullptr, with_null, 3);
        materialize_show("null frame", e2);
    }
    try {
        throw realm::util::runtime_error("util runtime_error text");
    }
    catch (const std::exception& e) {
        std::string w = e.what();
        std::printf("  runtime_error what() prefix: %d\n",
                    int(w.rfind("util runtime_error text\nException backtrace:\n", 0) == 0));
    }
}

// util/sha_crypto.cpp: digests and HMACs, and the error paths. The probe
// interposes the OpenSSL EVP calls (an executable's definitions win over
// libcrypto's) so it can make any step fail and log the call order.
namespace {
int g_evp_fail = 0; // 1 init, 2 update, 3 final
std::string g_evp_log;
template <class F>
F evp_next(const char* name)
{
    return reinterpret_cast<F>(dlsym(RTLD_NEXT, name));
}
} // namespace
extern "C" int EVP_DigestInit_ex(EVP_MD_CTX* ctx, const EVP_MD* md, ENGINE* e)
{
    g_evp_log += "init ";
    if (g_evp_fail == 1)
        return 0;
    return evp_next<int (*)(EVP_MD_CTX*, const EVP_MD*, ENGINE*)>("EVP_DigestInit_ex")(ctx, md, e);
}
extern "C" int EVP_DigestUpdate(EVP_MD_CTX* ctx, const void* d, size_t n)
{
    g_evp_log += "update(" + std::to_string(n) + ") ";
    if (g_evp_fail == 2)
        return 0;
    return evp_next<int (*)(EVP_MD_CTX*, const void*, size_t)>("EVP_DigestUpdate")(ctx, d, n);
}
extern "C" int EVP_DigestFinal_ex(EVP_MD_CTX* ctx, unsigned char* out, unsigned int* n)
{
    g_evp_log += "final ";
    if (g_evp_fail == 3)
        return 0;
    return evp_next<int (*)(EVP_MD_CTX*, unsigned char*, unsigned int*)>("EVP_DigestFinal_ex")(ctx, out, n);
}
extern "C" void EVP_MD_CTX_free(EVP_MD_CTX* ctx)
{
    g_evp_log += ctx ? "free " : "free(null) ";
    evp_next<void (*)(EVP_MD_CTX*)>("EVP_MD_CTX_free")(ctx);
}

namespace {
std::string hex(const unsigned char* p, size_t n)
{
    std::string r;
    char b[3];
    for (size_t i = 0; i < n; ++i) {
        std::snprintf(b, sizeof b, "%02x", p[i]);
        r += b;
    }
    return r;
}
} // namespace

void sha_crypto_checks()
{
    using namespace realm::util;
    std::printf("sha_crypto:\n");
    std::string big(1000, '\0');
    for (size_t i = 0; i < big.size(); ++i)
        big[i] = char(i * 7 + 3);
    const std::string inputs[] = {"", "abc", "The quick brown fox jumps over the lazy dog", big};
    unsigned char key[32];
    for (int i = 0; i < 32; ++i)
        key[i] = uint8_t(0xA0 + i);
    for (const auto& in : inputs) {
        unsigned char out[64];
        std::memset(out, 0xEE, sizeof out);
        g_evp_log.clear();
        sha1(in.data(), in.size(), out);
        std::printf("  sha1[%zu]: %s | %s\n", in.size(), hex(out, 24).c_str(), g_evp_log.c_str());
        std::memset(out, 0xEE, sizeof out);
        g_evp_log.clear();
        sha256(in.data(), in.size(), out);
        std::printf("  sha256[%zu]: %s | %s\n", in.size(), hex(out, 36).c_str(), g_evp_log.c_str());
        std::memset(out, 0xEE, sizeof out);
        Span<const uint8_t> span(reinterpret_cast<const uint8_t*>(in.data()), in.size());
        hmac_sha224(span, Span<uint8_t, 28>(out, 28), Span<const uint8_t, 32>(key, 32));
        std::printf("  hmac_sha224[%zu]: %s\n", in.size(), hex(out, 32).c_str());
        std::memset(out, 0xEE, sizeof out);
        hmac_sha256(span, Span<uint8_t, 32>(out, 32), Span<const uint8_t, 32>(key, 32));
        std::printf("  hmac_sha256[%zu]: %s\n", in.size(), hex(out, 36).c_str());
    }
    for (int fail = 1; fail <= 3; ++fail) {
        for (int which = 0; which < 2; ++which) {
            unsigned char out[32];
            g_evp_fail = fail;
            g_evp_log.clear();
            try {
                if (which == 0)
                    sha1("data", 4, out);
                else
                    sha256("data", 4, out);
                std::printf("  fail %d %s: no exception\n", fail, which ? "sha256" : "sha1");
            }
            catch (const std::runtime_error& e) {
                std::string w = e.what();
                const auto* base = dynamic_cast<const detail::ExceptionWithBacktraceBase*>(&e);
                std::printf("  fail %d %s: %s message=\"%s\" what-prefix=%d bt=%zu | %s\n", fail,
                            which ? "sha256" : "sha1", typeid(e).name(), base ? base->message() : "<no base>",
                            int(base && w.rfind(std::string(base->message()) + "\nException backtrace:\n", 0) == 0),
                            base ? size_t(base->backtrace().m_len > 1) : size_t(99), g_evp_log.c_str());
            }
            g_evp_fail = 0;
        }
    }
    {
        // util::runtime_error's vtable, RTTI and destructors (D0 through a
        // base pointer) - defined in Rust for the hybrid.
        std::exception* e = new realm::util::runtime_error("heap util::runtime_error");
        std::printf("  heap: %s message=\"%s\"\n", typeid(*e).name(),
                    dynamic_cast<detail::ExceptionWithBacktraceBase*>(e)->message());
        delete e;
        std::printf("  deleted through std::exception*\n");
    }
}

// column_binary.cpp: BinaryColumn::get_at, cached and uncached, over
// several leaves, nulls, small and big blobs, and a chunked (> 16 MiB) blob.
void column_binary_checks()
{
    using namespace realm;
    std::printf("column_binary:\n");
    BinaryColumn col(Allocator::get_default());
    col.create();
    std::vector<std::string> keep;
    auto blob = [&](size_t n, char seed) {
        keep.emplace_back(n, seed);
        for (size_t i = 0; i < n; ++i)
            keep.back()[i] = char(seed + i * 13);
        return BinaryData(keep.back().data(), n);
    };
    const size_t rows = 2600;
    for (size_t i = 0; i < rows; ++i) {
        if (i % 97 == 0)
            col.add(BinaryData());
        else if (i % 101 == 0)
            col.add(blob(0, 'e'));
        else
            col.add(blob(i % 11 == 0 ? 300 + i % 50 : i % 40, char(i)));
    }
    col.add(blob(17 * 1024 * 1024 + 5, 'B'));
    auto show = [&](const char* label, size_t ndx, size_t start) {
        size_t pos = start;
        uint64_t h = 1469598103934665603ull;
        size_t total = 0;
        int chunks = 0;
        bool null_data = false;
        size_t first_pos = 0;
        do {
            BinaryData d = col.get_at(ndx, pos);
            if (chunks == 0)
                first_pos = pos;
            null_data = d.data() == nullptr;
            for (size_t i = 0; i < d.size(); ++i)
                h = (h ^ uint8_t(d.data()[i])) * 1099511628211ull;
            total += d.size();
            ++chunks;
        } while (pos != 0 && chunks < 10);
        // bptree_access caches the leaf it visits, so later calls take the
        // cached path: print the bounds after each read.
        std::printf("  %s[%zu]: total %zu chunks %d pos %zu null %d hash %016llx cache [%zd, %zd)\n", label, ndx,
                    total, chunks, first_pos, int(null_data), (unsigned long long)h,
                    ssize_t(col.m_cached_leaf_begin), ssize_t(col.m_cached_leaf_end));
    };
    const size_t probes[] = {0, 1, 11, 97, 101, 999, 1000, 1001, 1500, 2599, rows};
    std::printf("  cache [%zu, %zu)\n", col.m_cached_leaf_begin == size_t(-1) ? 0 : col.m_cached_leaf_begin,
                col.m_cached_leaf_end == size_t(-1) ? 0 : col.m_cached_leaf_end);
    for (size_t n : probes)
        show("natural", n, 0);
    col.invalidate_leaf_cache();
    for (size_t n : probes)
        show("uncached", n, 0);
    show("uncached from 5", 1500, 5);
    (void)col.get(1200); // may cache a leaf
    std::printf("  cache [%zu, %zu)\n", col.m_cached_leaf_begin == size_t(-1) ? 0 : col.m_cached_leaf_begin,
                col.m_cached_leaf_end == size_t(-1) ? 0 : col.m_cached_leaf_end);
    for (size_t n : probes)
        show("after get", n, 0);
    col.destroy();
}

// global_key.cpp: stream insertion (including the inlined manipulators and
// fill initialisation), to_string, from_string, extraction, and the Mixed
// constructor.
namespace {
int g_widen_calls = 0;
struct LoggingCtype : std::ctype<char> {
    char do_widen(char c) const override
    {
        ++g_widen_calls;
        return c;
    }
};
void gk_stream_state(const char* label, std::ostream& os, const std::string& text)
{
    std::printf("  %s: \"%s\" width %ld flags %x fill '%c' state %d\n", label, text.c_str(), long(os.width()),
                unsigned(os.flags()), os.fill(), int(os.rdstate()));
}
} // namespace

void global_key_checks()
{
    using namespace realm;
    std::printf("global_key:\n");
    const GlobalKey keys[] = {GlobalKey(0, 0), GlobalKey(1, 2), GlobalKey(0xabc, 0x12345),
                              GlobalKey(~0ull, ~0ull), GlobalKey(0x10000, 0xffff), GlobalKey()};
    for (const auto& k : keys) {
        std::ostringstream os;
        os << k;
        gk_stream_state("fresh", os, os.str());
        std::string t = k.to_string();
        std::printf("    to_string \"%s\" cap %zu\n", t.c_str(), t.capacity());
    }
    {
        std::ostringstream os;
        os.width(9);
        os.setf(std::ios_base::left | std::ios_base::oct | std::ios_base::showbase | std::ios_base::uppercase);
        os.fill('*');
        os << 'x' << GlobalKey(0xBEEF, 0xA) << 12 << '|';
        gk_stream_state("preset", os, os.str());
    }
    {
        std::ostringstream os;
        os.imbue(std::locale(std::locale::classic(), new LoggingCtype));
        g_widen_calls = 0;
        os << GlobalKey(3, 4);
        int first = g_widen_calls;
        os << GlobalKey(5, 6);
        gk_stream_state("custom ctype", os, os.str());
        std::printf("    widen calls %d then %d\n", first, g_widen_calls);
    }
    {
        std::ostringstream os;
        os.setstate(std::ios_base::badbit);
        os << GlobalKey(7, 8);
        gk_stream_state("bad stream", os, os.str());
    }
    const char* inputs[] = {"{0-0}", "{1-2}", "{abc-DEF}", "{ffffffffffffffff-ffffffffffffffff}",
                            "{10000000000000000-1}", "{1-10000000000000000}", "{0-}", "{-1}", "{1-2-3}",
                            "{1-2", "1-2}", "{1}", "{}", "{1-2}x", " {1-2}", "{0x1-2}", "{1 -2}", "{g-1}",
                            "{0b1-1}", "{12345678-9abcdef0}", "{-}", "{--}", "{1--}"};
    for (const char* in : inputs) {
        try {
            GlobalKey k = GlobalKey::from_string(StringData(in));
            std::printf("  from_string \"%s\": hi %llx lo %llx\n", in, (unsigned long long)k.hi(),
                        (unsigned long long)k.lo());
        }
        catch (const InvalidArgument& e) {
            std::printf("  from_string \"%s\": InvalidArgument code %d \"%s\"\n", in, int(e.code()), e.what());
        }
    }
    const char* streams[] = {"{1-2}", "   {a-b}rest", "{zz-1}tail", "{1-2", "", "   ", "{1-2}{3-4}", "x}y",
                             "{12345678-9abcdef0}{1}", "{0-0}"};
    for (const char* in : streams) {
        for (int noskip = 0; noskip < 2; ++noskip) {
            std::istringstream is(in);
            if (noskip)
                is >> std::noskipws;
            GlobalKey k(5, 5);
            std::string seen;
            for (int i = 0; i < 3; ++i) {
                is >> k;
                char b[80];
                std::snprintf(b, sizeof b, "[%llx-%llx st%d]", (unsigned long long)k.hi(),
                              (unsigned long long)k.lo(), int(is.rdstate()));
                seen += b;
                if (!is)
                    break;
            }
            is.clear();
            std::string rest((std::istreambuf_iterator<char>(is)), std::istreambuf_iterator<char>());
            std::printf("  extract%s \"%s\": %s rest \"%s\"\n", noskip ? " noskipws" : "", in, seen.c_str(),
                        rest.c_str());
        }
    }
    {
        std::istringstream is("{zz}");
        is.exceptions(std::ios_base::failbit);
        GlobalKey k(5, 5);
        try {
            is >> k;
            std::printf("  extract with exceptions: no throw\n");
        }
        catch (const std::ios_base::failure&) {
            std::printf("  extract with exceptions: ios_base::failure, key %llx-%llx\n", (unsigned long long)k.hi(),
                        (unsigned long long)k.lo());
        }
    }
    const Mixed pks[] = {Mixed(),
                         Mixed(int64_t(0)),
                         Mixed(int64_t(-1)),
                         Mixed(int64_t(123456789)),
                         Mixed(StringData("")),
                         Mixed(StringData("abc")),
                         Mixed(StringData("a much longer primary key string value")),
                         Mixed(ObjectId("0123456789abcdef01234567")),
                         Mixed(UUID("01234567-89ab-cdef-fedc-ba9876543210")),
                         Mixed(true),
                         Mixed(2.5),
                         Mixed(Timestamp(1, 2))};
    for (const auto& m : pks) {
        GlobalKey k(m);
        std::printf("  GlobalKey(Mixed type %d): hi %016llx lo %016llx\n", m.is_null() ? -1 : int(m.get_type()),
                    (unsigned long long)k.hi(), (unsigned long long)k.lo());
    }
}

// --- tokenizer.cpp ---
// Replacement operator new/delete: while g_alloc_log is set, every
// allocation and sized free is recorded, so the probe compares the exact
// allocation sequence of the two stacks, not just the results.
static bool g_alloc_log = false;
static char g_alloc_buf[1 << 16];
static size_t g_alloc_len = 0;
static void alloc_note(char c, size_t n)
{
    if (g_alloc_log && g_alloc_len + 32 < sizeof g_alloc_buf)
        g_alloc_len += size_t(std::snprintf(g_alloc_buf + g_alloc_len, 32, "%c%zu ", c, n));
}
void* operator new(size_t n)
{
    void* p = std::malloc(n ? n : 1);
    if (!p)
        throw std::bad_alloc();
    alloc_note('+', n);
    return p;
}
void operator delete(void* p) noexcept
{
    if (p)
        alloc_note('-', 0);
    std::free(p);
}
void operator delete(void* p, size_t n) noexcept
{
    alloc_note('-', n);
    std::free(p);
}
static void alloc_begin()
{
    g_alloc_len = 0;
    g_alloc_buf[0] = 0;
    g_alloc_log = true;
}
static void alloc_end(const char* what)
{
    g_alloc_log = false;
    std::printf("    allocs %s: %s\n", what, g_alloc_buf);
}

// util/logger.cpp builds its categories at static-init time. Record every
// allocation from the first constructor on (priority 101 runs before every
// unprioritised initializer of both stacks) until main() starts; the order of
// the initializers differs between the stacks (Rust's run first), so the
// probe compares the sorted multiset of sizes.
static std::string g_startup_allocs;
__attribute__((constructor(101))) static void startup_alloc_begin()
{
    alloc_begin();
}
static std::string startup_allocs_sorted()
{
    std::istringstream in(std::string(g_alloc_buf, g_alloc_len));
    std::vector<std::string> v{std::istream_iterator<std::string>(in), std::istream_iterator<std::string>()};
    // query_value.cpp's attribute_map (a 1440-byte std::vector built at
    // static-init time) is a Rust static in the hybrid, a documented deviation
    // (query_value.rs): drop one +1440 on both stacks.
    auto it = std::find(v.begin(), v.end(), "+1440");
    if (it != v.end())
        v.erase(it);
    std::sort(v.begin(), v.end());
    std::string r;
    for (auto& e : v)
        r += e + " ";
    return r;
}

static void tok_print_set_node(const std::_Rb_tree_node_base* n, std::string& out)
{
    if (!n) {
        out += ".";
        return;
    }
    auto s = reinterpret_cast<const std::string*>(reinterpret_cast<const char*>(n) + sizeof(std::_Rb_tree_node_base));
    char b[48];
    std::snprintf(b, sizeof b, "(%s%s/%zu ", n->_M_color == std::_S_red ? "r:" : "b:", s->c_str(), s->capacity());
    out += b;
    tok_print_set_node(n->_M_left, out);
    out += " ";
    tok_print_set_node(n->_M_right, out);
    out += ")";
}

static void tok_print_set(const char* name, const std::set<std::string>& st)
{
    auto hdr = reinterpret_cast<const std::_Rb_tree_node_base*>(reinterpret_cast<const char*>(&st) + 8);
    std::string shape;
    tok_print_set_node(hdr->_M_parent, shape);
    std::string items;
    for (auto& x : st)
        items += "[" + x + "]";
    bool lm = st.empty() ? hdr->_M_left == hdr : hdr->_M_left == std::_Rb_tree_node_base::_S_minimum(hdr->_M_parent);
    bool rm = st.empty() ? hdr->_M_right == hdr : hdr->_M_right == std::_Rb_tree_node_base::_S_maximum(hdr->_M_parent);
    bool par = !hdr->_M_parent || hdr->_M_parent->_M_parent == hdr;
    std::printf("    %s size %zu %s\n      tree %s lm%d rm%d par%d\n", name, st.size(), items.c_str(), shape.c_str(),
                int(lm), int(rm), int(par));
}

static void tok_print_info(const realm::TokenInfoMap& m)
{
    auto hdr = reinterpret_cast<const std::_Rb_tree_node_base*>(reinterpret_cast<const char*>(&m) + 8);
    std::printf("    info size %zu root color %d\n", m.size(), hdr->_M_parent ? int(hdr->_M_parent->_M_color) : -1);
    for (auto& [k, ti] : m) {
        std::string pos, rng;
        for (auto p : ti.positions)
            pos += std::to_string(p) + ",";
        for (auto& r : ti.ranges)
            rng += "(" + std::to_string(r.first) + "," + std::to_string(r.second) + ")";
        std::printf("      [%s/%zu] w %a f %a pos %s cap %zu rng %s cap %zu\n", k.c_str(), k.capacity(), ti.weight,
                    ti.frequency, pos.c_str(), ti.positions.capacity(), rng.c_str(), ti.ranges.capacity());
    }
}

// A tokenizer with its own next(): splits at ',' and can throw after a
// number of calls. Checks that the ported functions dispatch through the
// vtable and clean up when next() throws.
struct CommaTokenizer : realm::Tokenizer {
    int calls = 0;
    int throw_at = -1;
    Tokenizer& reset(std::string_view text) override
    {
        std::printf("      CommaTokenizer::reset(%zu)\n", text.size());
        return Tokenizer::reset(text);
    }
    bool next() override
    {
        if (++calls == throw_at)
            throw std::runtime_error("next failed");
        m_size = 0;
        bool any = false;
        while (m_cur_pos < m_end_pos) {
            char c = *m_cur_pos++;
            if (c == ',') {
                if (any)
                    break;
                continue;
            }
            if (!any)
                m_start = unsigned(m_cur_pos - m_start_pos - 1);
            any = true;
            m_buffer[m_size++] = c;
            m_end = unsigned(m_cur_pos - m_start_pos);
        }
        return any;
    }
};

void tokenizer_checks()
{
    using namespace realm;
    std::printf("tokenizer:\n");
    std::string longw(70, 'q');
    longw[3] = 'Q';
    std::string many;
    unsigned seed = 7;
    for (int i = 0; i < 300; ++i) {
        seed = seed * 1103515245u + 12345u;
        many += "w" + std::to_string((seed >> 16) % 97) + (i % 5 == 0 ? std::string(14 + i % 4, 'x') : "") + " ";
    }
    const std::string texts[] = {
        "Hello, World! hello WORLD again",
        "\xc3\x85ngstr\xc3\xb6m Caf\xc3\xa9 na\xc3\xafve \xc3\x86\xc3\x98\xc3\x85 \xc3\xa6\xc3\xb8\xc3\xa5 \xc3\x9f "
        "\xc3\xbe \xc3\xbf \xc3\x97x \xc3\xb7y \xc2\xa9z \xc3\x90\xc3\xb0",
        "\xe6\x97\xa5\xe6\x9c\xac text \xf0\x9f\x98\x80" "emoji mixed\xe4\xb8\xad" "words",
        longw + " " + std::string(15, 'a') + " " + std::string(16, 'b') + " " + std::string(30, 'c') + " " +
            std::string(31, 'd') + " " + std::string(63, 'e') + "\xc3\xa9 " + std::string(62, 'f') + "\xc3\xa9",
        "tail\xc3",
        "abc\xe6",
        "x \xf0\x9f",
        "a1 b2 a1 a1 c3 b2 a1 d4",
        "",
        "   \t\n  ",
        many,
    };
    for (auto& text : texts) {
        std::string shown = text.size() > 60 ? text.substr(0, 60) + "..." : text;
        std::printf("  text \"%s\" (%zu)\n", shown.c_str(), text.size());
        {
            auto tok = Tokenizer::get_instance();
            tok->reset(text);
            std::string seq;
            int n = 0;
            while (tok->next() && n++ < 12) {
                char b[160];
                std::snprintf(b, sizeof b, "[%.*s %u-%u sz%zu cur%td]", int(tok->m_size), tok->m_buffer, tok->m_start,
                              tok->m_end, tok->m_size, tok->m_cur_pos - tok->m_start_pos);
                seq += b;
            }
            std::printf("    next %s end size %zu cur%td\n", seq.c_str(), tok->m_size,
                        tok->m_cur_pos - tok->m_start_pos);
        }
        auto tok = Tokenizer::get_instance();
        tok->reset(text);
        alloc_begin();
        auto all = tok->get_all_tokens();
        alloc_end("get_all_tokens");
        tok_print_set("all", all);
        tok->reset(text);
        alloc_begin();
        auto info = tok->get_token_info();
        alloc_end("get_token_info");
        tok_print_info(info);
        alloc_begin();
        tok.reset();
        alloc_end("destroy");
    }
    const char* queries[] = {"foo bar -baz", "Foo* bar*", "a -a", "foo!bar", "-x!y", "-", "  \t\n ", "",
                             "x -y -y y*", "\xc3\x9cn\xc3\xafcode -\xc3\x89" "COLE", "pre*fix", "ab*", "a* a",
                             "averyveryverylongword -anotherverylongwordhere fifteenchars1 sixteenchars1234*",
                             "- -", "--x", "zeta alpha mid beta -omega -gamma -delta kappa* lambda",
                             "same same -other -other", "!!! -???", "abc -ABC"};
    for (const char* q : queries) {
        std::printf("  search \"%s\"\n", q);
        auto tok = Tokenizer::get_instance();
        tok->reset(q);
        alloc_begin();
        try {
            auto [incl, excl] = tok->get_search_tokens();
            alloc_end("get_search_tokens");
            tok_print_set("includes", incl);
            tok_print_set("excludes", excl);
            alloc_begin();
        }
        catch (const InvalidArgument& e) {
            alloc_end("get_search_tokens (threw)");
            std::printf("    InvalidArgument code %d \"%s\"\n", int(e.code()), e.what());
            alloc_begin();
        }
        alloc_end("result destroyed");
        std::printf("    after: cur%td size %zu\n", tok->m_cur_pos - tok->m_start_pos, tok->m_size);
    }
    for (int throw_at = 0; throw_at < 5; ++throw_at) {
        for (int which = 0; which < 3; ++which) {
            CommaTokenizer ct;
            ct.throw_at = throw_at;
            const char* t = which == 2 ? "abc ab*  zz  -q" : "one,two,,one,three-and-more-than-sixteen,two";
            ct.reset(t);
            alloc_begin();
            try {
                if (which == 0) {
                    auto s = ct.get_all_tokens();
                    alloc_end("comma all");
                    tok_print_set("comma all", s);
                }
                else if (which == 1) {
                    auto m = ct.get_token_info();
                    alloc_end("comma info");
                    tok_print_info(m);
                }
                else {
                    auto [a, b] = ct.get_search_tokens();
                    alloc_end("comma search");
                    tok_print_set("comma incl", a);
                    tok_print_set("comma excl", b);
                }
            }
            catch (const std::exception& e) {
                alloc_end("comma (threw)");
                std::printf("    which %d throw_at %d: %s\n", which, throw_at, e.what());
            }
        }
    }
}

// operator>>(istream&, GlobalKey&): the C++ try also covers the reads, so an
// InvalidArgument rethrown by the stream (exceptions(badbit)) takes the
// handler; other exceptions propagate. Allocation logs show from_string's
// throw on a parse failure.
struct ThrowingBuf : std::streambuf {
    std::string data;
    size_t pos = 0, throw_at;
    int kind;
    char ch;
    ThrowingBuf(std::string d, size_t at, int k)
        : data(std::move(d))
        , throw_at(at)
        , kind(k)
    {
    }
    int_type underflow() override
    {
        if (pos == throw_at) {
            if (kind == 0)
                throw realm::InvalidArgument("buffer says no");
            throw std::runtime_error("buffer failed");
        }
        if (pos >= data.size())
            return traits_type::eof();
        ch = data[pos];
        setg(&ch, &ch, &ch + 1);
        ++pos;
        return traits_type::to_int_type(ch);
    }
};

void global_key_extract_checks()
{
    using namespace realm;
    std::printf("global_key extract:\n");
    for (int kind = 0; kind < 2; ++kind) {
        for (size_t at : {0, 3, 9}) {
            for (int mask = 0; mask < 3; ++mask) {
                ThrowingBuf buf("{12-34}{5-6}", at, kind);
                std::istream is(&buf);
                if (mask == 1)
                    is.exceptions(std::ios_base::badbit);
                if (mask == 2)
                    is.exceptions(std::ios_base::failbit);
                GlobalKey k(5, 5);
                std::string seen;
                try {
                    for (int i = 0; i < 2; ++i) {
                        is >> k;
                        char b[64];
                        std::snprintf(b, sizeof b, "[%llx-%llx st%d]", (unsigned long long)k.hi(),
                                      (unsigned long long)k.lo(), int(is.rdstate()));
                        seen += b;
                    }
                }
                catch (const InvalidArgument& e) {
                    seen += std::string("InvalidArgument:") + e.what();
                }
                catch (const std::ios_base::failure&) {
                    seen += "ios_base::failure";
                }
                catch (const std::exception& e) {
                    seen += std::string("exception:") + e.what();
                }
                std::printf("  kind %d at %zu mask %d: %s key %llx-%llx st%d\n", kind, at, mask, seen.c_str(),
                            (unsigned long long)k.hi(), (unsigned long long)k.lo(), int(is.rdstate()));
            }
        }
    }
    for (const char* in : {"{zz-1}", "{12345678901234567-1}", "{1-2}", "{abcdefabcdefabcd-1234567812345678}x"}) {
        std::istringstream is(in);
        GlobalKey k(5, 5);
        alloc_begin();
        is >> k;
        alloc_end(in);
        std::printf("    key %llx-%llx st%d\n", (unsigned long long)k.hi(), (unsigned long long)k.lo(),
                    int(is.rdstate()));
    }
}

// exceptions.cpp: every class's RTTI, vtable and destructors, the
// constructors' messages and allocations, the Exception accessors, and
// exception_to_status() on each kind of exception.
struct ProbeStdException : std::exception {
    const char* what() const noexcept override
    {
        return "probe what";
    }
};
struct ProbeLongNameStdExceptionSubclassForDemangling : std::runtime_error {
    ProbeLongNameStdExceptionSubclassForDemangling()
        : std::runtime_error(std::string(40, 'w'))
    {
    }
};

namespace {
// Internal linkage: GCC marks the typeinfo name with a leading '*'.
struct AnonStdException : std::exception {
    const char* what() const noexcept override
    {
        return "anon what";
    }
};
} // namespace

static void exc_describe(const char* label, const std::exception& e)
{
    std::printf("  %s: type=%s what=\"%s\"", label, typeid(e).name(), e.what());
    if (auto x = dynamic_cast<const realm::Exception*>(&e)) {
        std::string_view r = x->reason();
        std::string_view cs = x->code_string();
        std::printf(" code=%d code_string=%.*s reason_len=%zu reason_is_what=%d cat=%u status_code=%d", int(x->code()),
                    int(cs.size()), cs.data(), r.size(), int(r.data() == e.what()), unsigned(x->category().m_value),
                    int(x->to_status().code()));
        std::printf(" logic=%d runtime=%d invarg=%d", dynamic_cast<const realm::LogicError*>(&e) != nullptr,
                    dynamic_cast<const realm::RuntimeError*>(&e) != nullptr,
                    dynamic_cast<const realm::InvalidArgument*>(&e) != nullptr);
    }
    std::printf("\n");
}

template <class T, class Make>
static void exc_case(const char* label, Make make)
{
    alloc_begin();
    try {
        throw make();
    }
    catch (const T& e) {
        alloc_end(label);
        exc_describe(label, e);
        alloc_begin();
        realm::Status st = realm::exception_to_status();
        alloc_end("  to_status");
        std::printf("    status: %d \"%s\" same_info=%d\n", int(st.code()), st.reason().c_str(),
                    int(st.reason().data() == e.what()));
        alloc_begin();
    }
    alloc_end("  after catch");
    // Heap object destroyed through the vtable (D0).
    alloc_begin();
    std::exception* p = new T(make());
    delete p;
    alloc_end("  new/delete");
}

void exceptions_checks()
{
    using namespace realm;
    std::printf("exceptions:\n");
    std::printf("  sizes %zu %zu %zu %zu %zu\n", sizeof(Exception), sizeof(UnsupportedFileFormatVersion),
                sizeof(OutOfBounds), sizeof(FileAccessError), sizeof(KeyNotFound));
    exc_case<Exception>("Exception", [] { return Exception(ErrorCodes::RuntimeError, "base exception"); });
    exc_case<Exception>("Exception long", [] { return Exception(ErrorCodes::LogicError, std::string(16, 'x')); });
    exc_case<Exception>("Exception empty", [] { return Exception(ErrorCodes::LogicError, std::string_view()); });
    exc_case<Exception>("Exception OK status", [] { return Exception(Status::OK()); });
    exc_case<Exception>("Exception(Status)",
                        [] { return Exception(Status(ErrorCodes::BadVersion, std::string(30, 's'))); });
    exc_case<UnsupportedFileFormatVersion>("UnsupportedFileFormatVersion",
                                           [] { return UnsupportedFileFormatVersion(-17); });
    {
        UnsupportedFileFormatVersion u(9);
        std::printf("  source_version %d\n", u.source_version);
    }
    exc_case<KeyAlreadyUsed>("KeyAlreadyUsed", [] { return KeyAlreadyUsed("k"); });
    exc_case<LogicError>("LogicError", [] { return LogicError(ErrorCodes::IllegalOperation, "le"); });
    exc_case<RuntimeError>("RuntimeError", [] { return RuntimeError(ErrorCodes::RuntimeError, "re"); });
    exc_case<RuntimeError>("RuntimeError(Status&&)", [] {
        Status s(ErrorCodes::FileNotFound, "from status");
        return RuntimeError(std::move(s));
    });
    exc_case<MaximumFileSizeExceeded>("MaximumFileSizeExceeded", [] { return MaximumFileSizeExceeded("m"); });
    exc_case<OutOfDiskSpace>("OutOfDiskSpace", [] { return OutOfDiskSpace("disk"); });
    exc_case<MultipleSyncAgents>("MultipleSyncAgents", [] { return MultipleSyncAgents(); });
    exc_case<AddressSpaceExhausted>("AddressSpaceExhausted", [] { return AddressSpaceExhausted("as"); });
    exc_case<InvalidArgument>("InvalidArgument(msg)", [] { return InvalidArgument("bad arg"); });
    exc_case<InvalidArgument>("InvalidArgument(code,msg)",
                              [] { return InvalidArgument(ErrorCodes::InvalidName, std::string(20, 'n')); });
    exc_case<InvalidColumnKey>("InvalidColumnKey", [] { return InvalidColumnKey(); });
    exc_case<InvalidColumnKey>("InvalidColumnKey(name)", [] { return InvalidColumnKey(std::string("col")); });
    exc_case<NoSuchTable>("NoSuchTable", [] { return NoSuchTable(); });
    exc_case<TableNameInUse>("TableNameInUse", [] { return TableNameInUse(); });
    exc_case<KeyNotFound>("KeyNotFound", [] { return KeyNotFound("no key"); });
    exc_case<NotNullable>("NotNullable", [] { return NotNullable("nn"); });
    exc_case<PropertyTypeMismatch>("PropertyTypeMismatch", [] { return PropertyTypeMismatch("Obj", "prop"); });
    exc_case<OutOfBounds>("OutOfBounds empty", [] { return OutOfBounds("get", 3, 0); });
    exc_case<OutOfBounds>("OutOfBounds max", [] { return OutOfBounds("Lst::set", 12, 5); });
    exc_case<OutOfBounds>("OutOfBounds huge", [] { return OutOfBounds(std::string(40, 'c'), size_t(-1), size_t(-1)); });
    {
        OutOfBounds o("x", 7, 9);
        std::printf("  OutOfBounds index=%zu size=%zu\n", o.index, o.size);
    }
    exc_case<InvalidEncryptionKey>("InvalidEncryptionKey", [] { return InvalidEncryptionKey(); });
    exc_case<StaleAccessor>("StaleAccessor", [] { return StaleAccessor("stale"); });
    exc_case<IllegalOperation>("IllegalOperation", [] { return IllegalOperation("illegal"); });
    exc_case<NoSubscriptionForWrite>("NoSubscriptionForWrite", [] { return NoSubscriptionForWrite("nsw"); });
    exc_case<WrongTransactionState>("WrongTransactionState", [] { return WrongTransactionState("wts"); });
    exc_case<InvalidTableRef>("InvalidTableRef", [] { return InvalidTableRef("itr"); });
    exc_case<SerializationError>("SerializationError", [] { return SerializationError("ser"); });
    exc_case<NotImplemented>("NotImplemented", [] { return NotImplemented(); });
    exc_case<MigrationFailed>("MigrationFailed", [] { return MigrationFailed("mf"); });
    exc_case<SyncSchemaMigrationFailed>("SyncSchemaMigrationFailed", [] { return SyncSchemaMigrationFailed("ssmf"); });
    exc_case<ObjectAlreadyExists>("ObjectAlreadyExists", [] { return ObjectAlreadyExists(std::string("Person"), 42); });
    exc_case<CrossTableLinkTarget>("CrossTableLinkTarget", [] { return CrossTableLinkTarget(std::string("T")); });
    exc_case<FileAccessError>("FileAccessError short",
                              [] { return FileAccessError(ErrorCodes::FileNotFound, "nf", "/p", 2); });
    exc_case<FileAccessError>("FileAccessError long", [] {
        return FileAccessError(ErrorCodes::PermissionDenied, std::string(17, 'm'), std::string(33, 'p'), 13);
    });
    exc_case<FileAccessError>("FileAccessError empty path",
                              [] { return FileAccessError(ErrorCodes::FileAlreadyExists, "e", std::string_view()); });
    {
        FileAccessError f(ErrorCodes::FileNotFound, "msg", std::string(20, 'q'), 5);
        std::printf("  FileAccessError path=%.*s errno=%d\n", int(f.get_path().size()), f.get_path().data(),
                    f.get_errno());
    }
    exc_case<SystemError>("SystemError", [] { return SystemError(ENOENT, "sys"); });
    exc_case<query_parser::SyntaxError>("SyntaxError", [] { return query_parser::SyntaxError("syn"); });
    exc_case<query_parser::InvalidQueryError>("InvalidQueryError",
                                              [] { return query_parser::InvalidQueryError("iqe"); });
    exc_case<query_parser::InvalidQueryArgError>("InvalidQueryArgError",
                                                 [] { return query_parser::InvalidQueryArgError("iqae"); });
    // Copies share the ErrorInfo (refcount); the last one frees it.
    {
        alloc_begin();
        {
            KeyNotFound a("shared");
            KeyNotFound b(a);
            std::printf("  copy shares info=%d\n", int(a.reason().data() == b.reason().data()));
        }
        alloc_end("copy");
    }
    // Non-realm exceptions.
    exc_case<std::runtime_error>("std::runtime_error", [] { return std::runtime_error("rt"); });
    exc_case<std::logic_error>("std::logic_error long", [] { return std::logic_error(std::string(50, 'L')); });
    exc_case<ProbeStdException>("ProbeStdException", [] { return ProbeStdException(); });
    exc_case<ProbeLongNameStdExceptionSubclassForDemangling>("long type name",
                                                             [] { return ProbeLongNameStdExceptionSubclassForDemangling(); });
    exc_case<std::bad_alloc>("std::bad_alloc", [] { return std::bad_alloc(); });
    exc_case<AnonStdException>("AnonStdException", [] { return AnonStdException(); });
    // A typeinfo name with GCC's leading '*' (used for types compared by
    // address): the caught object's vptr is pointed at a copy of its vtable
    // whose typeinfo copy has such a name; matching uses the thrown type.
    try {
        throw ProbeStdException();
    }
    catch (ProbeStdException& e) {
        void** vptr = *reinterpret_cast<void***>(&e);
        void* fake_vtable[5];
        std::memcpy(fake_vtable, vptr - 2, sizeof fake_vtable);
        void* fake_ti[3];
        std::memcpy(fake_ti, vptr[-1], sizeof fake_ti);
        static const char star_name[] = "*17ProbeStdException";
        fake_ti[1] = const_cast<char*>(star_name);
        fake_vtable[1] = fake_ti;
        *reinterpret_cast<void***>(&e) = fake_vtable + 2;
        realm::Status st = realm::exception_to_status();
        *reinterpret_cast<void***>(&e) = vptr;
        std::printf("  star-named type: %d \"%s\"\n", int(st.code()), st.reason().c_str());
    }
    // Construction from a null view with a length throws std::logic_error.
    {
        bool caught = false;
        try {
            Exception e(ErrorCodes::RuntimeError, std::string_view(nullptr, 3));
        }
        catch (const std::logic_error& e) {
            caught = std::strcmp(e.what(), "basic_string: construction from null is not valid") == 0;
        }
        check(caught, "Exception from null string_view throws logic_error");
        caught = false;
        try {
            FileAccessError f(ErrorCodes::FileNotFound, "m", std::string_view(nullptr, 1), 0);
        }
        catch (const std::logic_error& e) {
            caught = std::strcmp(e.what(), "basic_string: construction from null is not valid") == 0;
        }
        check(caught, "FileAccessError from null path throws logic_error");
    }
    // Rethrowing a non-std::exception is unreachable: it terminates.
    report_terminate_full("exception_to_status(int)", [] {
        try {
            throw 7;
        }
        catch (...) {
            (void)realm::exception_to_status();
        }
    });
}

// error_codes.cpp: every code's name and categories, from_string on names,
// prefixes and odd views, the list builders (with their allocations), and
// operator<<.
void error_codes_checks()
{
    using namespace realm;
    std::printf("error_codes:\n");
    alloc_begin();
    std::vector<ErrorCodes::Error> codes = ErrorCodes::get_all_codes();
    alloc_end("get_all_codes");
    std::printf("  codes %zu cap %zu\n", codes.size(), codes.capacity());
    std::string line;
    unsigned long hash = 0;
    auto describe = [&](int c) {
        auto code = ErrorCodes::Error(c);
        std::string_view s = ErrorCodes::error_string(code);
        unsigned cat = ErrorCodes::error_categories(code).m_value;
        ErrorCodes::Error back = ErrorCodes::from_string(s);
        std::ostringstream os;
        os << code;
        char b[160];
        std::snprintf(b, sizeof b, "%d=%.*s/%u/%d/%d ", c, int(s.size()), s.data(), cat, int(back),
                      int(os.str() == s));
        line += b;
    };
    for (auto c : codes)
        describe(int(c));
    for (int c : {0, 2000000, -1, 1, 999, 1000, 4999, 2147483647, -2147483647 - 1})
        describe(c);
    for (char ch : line)
        hash = hash * 131 + (unsigned char)ch;
    std::printf("  described %zu bytes hash %lx\n", line.size(), hash);
    std::printf("  %s\n", line.substr(0, 600).c_str());
    std::printf("  %s\n", line.substr(line.size() - 400).c_str());
    for (int c = -10; c < 5000; ++c) {
        unsigned cat = ErrorCodes::error_categories(ErrorCodes::Error(c)).m_value;
        if (cat)
            hash = hash * 31 + unsigned(c) * 7 + cat;
    }
    std::printf("  categories -10..5000 hash %lx\n", hash);
    const char buf[] = "BadVersionXYZ";
    for (std::string_view sv :
         {std::string_view(""), std::string_view(), std::string_view("Bad"), std::string_view(buf, 10),
          std::string_view(buf), std::string_view("badversion"), std::string_view("APIKeyAlreadyExists"),
          std::string_view("WrongTransactionState"), std::string_view("WrongTransactionStateX"),
          std::string_view("Z"), std::string_view("A"), std::string_view("unknown"), std::string_view("OK"),
          std::string_view("UnknownError"), std::string_view("RuntimeError\0x", 14)}) {
        std::printf("  from_string(%zu:%.*s) = %d\n", sv.size(), int(sv.size()), sv.data(),
                    int(ErrorCodes::from_string(sv)));
    }
    alloc_begin();
    std::vector<std::string_view> names = ErrorCodes::get_all_names();
    alloc_end("get_all_names");
    alloc_begin();
    auto list = ErrorCodes::get_error_list();
    alloc_end("get_error_list");
    bool same = names.size() == codes.size() && list.size() == codes.size();
    for (size_t i = 0; same && i < names.size(); ++i)
        same = list[i].first == names[i] && list[i].second == codes[i] && names[i].data()[names[i].size()] == 0;
    std::printf("  names %zu cap %zu, list %zu cap %zu, consistent %d, first %.*s last %.*s\n", names.size(),
                names.capacity(), list.size(), list.capacity(), int(same), int(names.front().size()),
                names.front().data(), int(names.back().size()), names.back().data());
    alloc_begin();
    { auto v = ErrorCodes::get_all_codes(); }
    { auto v = ErrorCodes::get_all_names(); }
    { auto v = ErrorCodes::get_error_list(); }
    alloc_end("build+destroy");
}


// --- replication.cpp ---
// Every Replication member runs on a real DB with in-realm history and a
// recording logger. Each phase prints the transaction log the encoder built
// (size + FNV) and the log lines, so instruction selection, the "newly
// created object" shortcut and every message format are compared. The DB
// logger's category is "storage" (Replication::would_log) while messages go
// to "object" (Logger::log), so the phases set the two thresholds apart.
namespace {
struct RecLogger : realm::util::Logger {
    bool quiet = false;
    void do_log(const realm::util::LogCategory& cat, Level level, const std::string& msg) override
    {
        if (quiet)
            return;
        // Drop "DB: <hash> Thread <id>: ".
        std::string m = msg;
        auto t = m.find(" Thread ");
        if (m.rfind("DB: ", 0) == 0 && t != std::string::npos) {
            auto c = m.find(": ", t);
            if (c != std::string::npos)
                m = m.substr(c + 2);
        }
        if (cat.get_name() == "Realm.Storage.Object")
            std::printf("    log %d %s\n", int(level), m.c_str());
    }
};
} // namespace

static void repl_dump(const char* what, realm::Transaction& tr)
{
    auto bd = tr.get_replication()->get_uncommitted_changes();
    Fnv h;
    for (size_t i = 0; i < bd.size(); ++i)
        h.add(uint64_t(uint8_t(bd.data()[i])));
    std::printf("  %s: changeset %zu bytes fnv %016llx\n", what, bd.size(), (unsigned long long)h.h);
}

static void repl_phase(const std::shared_ptr<RecLogger>& logger, const std::string& path, realm::util::Logger::Level storage,
                       realm::util::Logger::Level object, bool allocs)
{
    using namespace realm;
    using Level = util::Logger::Level;
    std::printf(" phase storage %d object %d\n", int(storage), int(object));
    logger->set_level_threshold(util::LogCategory::realm, Level::off);
    DBOptions opts;
    opts.logger = logger;
    auto db = DB::create(make_in_realm_history(), path, opts);
    logger->set_level_threshold(util::LogCategory::storage, storage);
    logger->set_level_threshold(util::LogCategory::object, object);
    if (allocs) {
        // Keep the DB's own messages (whose text holds a pointer-derived id)
        // out of the allocation log.
        logger->set_level_threshold(util::LogCategory::transaction, Level::off);
        logger->set_level_threshold(util::LogCategory::query, Level::off);
        logger->set_level_threshold(util::LogCategory::notification, Level::off);
    }
    auto rep = db->get_replication();
    for (int t = -1; t <= 5; ++t)
        std::printf("  history_type_name(%d) = %s\n", t, Replication::history_type_name(t));
    ColKey ci, cs, cli, css, cd, clp, cle, cll, cla, cm, cx, ei, pi;
    {
        auto wt = db->start_write();
        if (allocs)
            alloc_begin();
        auto A = wt->add_table("class_A");
        auto P = wt->add_table_with_primary_key("class_P", type_String, "id", true);
        auto E = wt->add_table("class_E", Table::Type::Embedded);
        auto X = wt->add_table("plainX");
        auto Q = wt->add_table_with_primary_key("Q", type_Int, "qid");
        ci = A->add_column(type_Int, "i");
        cs = A->add_column(type_String, "s", true);
        cli = A->add_column_list(type_Int, "li");
        css = A->add_column_set(type_String, "ss");
        cd = A->add_column_dictionary(type_Int, "d");
        clp = A->add_column(*P, "lp");
        cle = A->add_column(*E, "le");
        cll = A->add_column_list(*A, "ll");
        cla = A->add_column(*A, "la");
        cm = A->add_column(type_Mixed, "m");
        cx = A->add_column(type_Double, "gone");
        ei = E->add_column(type_Int, "ei");
        pi = P->add_column(type_Int, "pi");
        X->add_column(type_Int, "x");
        Q->add_column_dictionary(type_Mixed, "qd");
        A->remove_column(cx);
        wt->remove_table("plainX");
        if (allocs)
            alloc_end("schema");
        // Objects in tables of different indexes grow m_most_recently_created_object.
        if (allocs)
            alloc_begin();
        auto q = Q->create_object_with_primary_key(int64_t(7));
        auto p = P->create_object_with_primary_key(StringData("pk1"));
        auto a0 = A->create_object();
        auto a1 = A->create_object();
        a0.set(ci, 5);
        a0.create_and_set_linked_object(cle).set(ei, 1);
        a0.get_list<int64_t>(cli).add(1);
        p.set(pi, 3);
        q.get_dictionary(Q->get_column_key("qd")).insert("k", 1);
        a1.set(cla, a0.get_key());
        if (allocs)
            alloc_end("create");
        repl_dump("create", *wt);
        wt->commit();
    }
    {
        auto wt = db->start_write();
        if (allocs)
            alloc_begin();
        auto A = wt->get_table("class_A");
        auto P = wt->get_table("class_P");
        auto Q = wt->get_table("Q");
        auto a0 = *A->begin();
        auto a1 = A->get_object(1);
        auto p = *P->begin();
        a0.set(ci, 6);
        a0.add_int(ci, 3);
        // String Set: Replication::set evaluates value.to_string(80) even when unlogged.
        a0.set(cs, StringData("hello"));
        a0.set(cs, StringData("a long string value that will be cut by the log width limit, which is eighty bytes"));
        a0.set_null(cs);
        a0.set(clp, p.get_key());
        a0.set(cla, a1.get_key());
        a1.set(cla, a0.get_key());
        auto e = a0.get_linked_object(cle);
        e.set(ei, 2);
        a0.create_and_set_linked_object(cle).set(ei, 3);
        p.set(pi, 4);
        auto li = a0.get_list<int64_t>(cli);
        li.add(10);
        li.add(11);
        li.insert(0, 12);
        li.set(1, 13);
        li.move(0, 2);
        li.move(1, 1);
        li.remove(0);
        li.clear();
        auto ss = a0.get_set<String>(css);
        ss.insert("x");
        ss.insert("y");
        ss.erase("x");
        ss.clear();
        auto d = a0.get_dictionary(cd);
        d.insert("k1", 1);
        d.insert("k1", 2);
        d.insert("k2", 3);
        d.erase("k1");
        d.clear();
        auto ll = a0.get_linklist(cll);
        ll.add(a1.get_key());
        ll.add(a0.get_key());
        ll.set(1, a1.get_key());
        a1.remove(); // link_list_nullify + nullify_link
                a0.set(cle, null_key); // removes the embedded object
        A->create_object().remove();
        a0.set_collection(cm, CollectionType::List);
        auto ml = a0.get_list_ptr<Mixed>(cm);
        ml->add(Mixed(1));
        ml->insert_collection(1, CollectionType::Dictionary);
        auto nd = ml->get_dictionary(1);
        nd->insert("n", Mixed(2));
        nd->insert("n", Mixed("s"));
        nd->erase("n");
        ml->set(0, Mixed(p.get_link()));
        ml->insert(0, Mixed(ObjLink(A->get_key(), a0.get_key())));
        P->remove_object(p.get_key());
        auto qd = Q->begin()->get_dictionary(Q->get_column_key("qd"));
        qd.insert("k", 2);
        if (allocs)
            alloc_end("mutate");
        repl_dump("mutate", *wt);
        wt->commit();
    }
    {
        auto wt = db->start_write();
        wt->remove_table("Q");
        repl_dump("erase", *wt);
        wt->rollback();
    }
    rep = nullptr;
}

void replication_checks()
{
    using namespace realm;
    using Level = util::Logger::Level;
    std::printf("replication\n");
    char tmpl[] = "/tmp/unwind_replXXXXXX";
    std::string dir = mkdtemp(tmpl);
    auto logger = std::make_shared<RecLogger>();
    int n = 0;
    auto run = [&](Level storage, Level object, bool allocs) {
        std::string path = dir + "/r" + std::to_string(n++) + ".realm";
        repl_phase(logger, path, storage, object, allocs);
        util::File::try_remove(path);
        util::File::try_remove(path + ".lock");
        util::File::try_remove(path + ".note");
        util::File::try_remove(path + ".management/access_control.control.mx");
        util::File::try_remove(path + ".management/access_control.write.mx");
        util::File::try_remove(path + ".management/access_control.pid.mx");
        rmdir((path + ".management").c_str());
    };
    run(Level::trace, Level::trace, false);
    run(Level::trace, Level::off, false);
    run(Level::off, Level::trace, false);
    run(Level::debug, Level::debug, false);
    // Allocations: no logging at all, and the messages' arguments evaluated
    // (Replication::would_log passes) but not formatted (object is off).
    run(Level::off, Level::off, true);
    run(Level::trace, Level::off, true);
    rmdir(dir.c_str());
}

// util/serializer.cpp: print_value<T>, SerialisationState, Timestamp::to_string.
static void ser_show(const char* what, const std::string& s)
{
    std::printf("  %s: [", what);
    for (unsigned char c : s) {
        if (c < 32 || c >= 127)
            std::printf("\\x%02x", c);
        else
            std::putchar(c);
    }
    std::printf("] len %zu cap %zu\n", s.size(), s.capacity());
}
#define SER(label, expr)                                                                                          \
    do {                                                                                                         \
        try {                                                                                                    \
            alloc_begin();                                                                                       \
            std::string ser_s_ = (expr);                                                                         \
            alloc_end(label);                                                                                     \
            ser_show(label, ser_s_);                                                                              \
        }                                                                                                        \
        catch (const std::exception& e) {                                                                        \
            alloc_end(label);                                                                                     \
            std::printf("  %s: threw %s: %s\n", label, typeid(e).name(), e.what());                             \
        }                                                                                                        \
    } while (0)

void serializer_checks()
{
    using namespace realm;
    using namespace realm::util::serializer;
    std::printf("serializer\n");
    {
        const int64_t secs[] = {0, 1, -1, 59, 86399, 86400, -86400, -86401, 951782400, 1709251199,
                                253402300799LL, 253402300800LL, -62135596800LL, -62135596801LL,
                                -62198755200LL, -99999999999LL, 10000000000000LL, -10000000000000LL};
        const int32_t nanos[] = {0, 1, 999999999, 500000000, 1000};
        std::array<char, 32> buf;
        std::printf("  ts null: %s\n", Timestamp().to_string(buf));
        for (int64_t s : secs) {
            for (int32_t n : nanos) {
                int32_t ns = s < 0 ? -n : n;
                std::printf("  ts %lld %d: %s\n", (long long)s, ns, Timestamp(s, ns).to_string(buf));
            }
        }
        // Negative nanoseconds with zero seconds are valid timestamps too.
        std::printf("  ts 0 -1: %s\n", Timestamp(0, -1).to_string(buf));
        std::printf("  ts 0 -999999999: %s\n", Timestamp(0, -999999999).to_string(buf));
    }
    SER("bool t", print_value(true));
    SER("bool f", print_value(false));
    SER("null", print_value(realm::null()));
    const float floats[] = {0.0f, -0.0f, 1.5f, 0.1f, -3.25e-7f, 1e30f, 16777217.0f, 1.17549435e-38f, 1e-45f,
                            std::numeric_limits<float>::infinity(), -std::numeric_limits<float>::infinity(),
                            std::numeric_limits<float>::quiet_NaN(), -std::numeric_limits<float>::quiet_NaN()};
    for (float f : floats)
        SER("float", print_value(f));
    const double doubles[] = {0.0, -0.0, 0.1, 1.0 / 3, 1e300, -2.5e-310, 123456789012345678.0, 4.9e-324,
                              std::numeric_limits<double>::infinity(), std::numeric_limits<double>::quiet_NaN(),
                              -std::numeric_limits<double>::quiet_NaN()};
    for (double d : doubles)
        SER("double", print_value(d));
    {
        const std::string strs[] = {"",
                                    "abc",
                                    "hello world",
                                    "1234567890123",
                                    "12345678901234",
                                    "1234567890123456789012345678",
                                    "12345678901234567890123456789",
                                    "{|}~:;<=>?@!#$%&()*+,-./[]^_`",
                                    "a\"b",
                                    "quote' here",
                                    "tab\there",
                                    "back\\slash",
                                    std::string("nul\0x", 5),
                                    "\xc3\xa6\xc3\xb8\xc3\xa5",
                                    "\xc3",
                                    "\xc3"
                                    "A",
                                    "\x80",
                                    "\xf0\x9f\x98\x80 smile",
                                    "\xe2\x82",
                                    "\xff",
                                    "a long plain string with spaces that is far over thirty chars",
                                    "a long string with a \"quote\" that goes base64 for sure, ok",
                                    "x\ny",
                                    "1234567890123456789012\n"};
        SER("string null", print_value(StringData()));
        for (auto& s : strs)
            SER("string", print_value(StringData(s)));
        SER("binary null", print_value(BinaryData()));
        for (auto& s : strs)
            SER("binary", print_value(BinaryData(s.data(), s.size())));
    }
    SER("ts null", print_value(Timestamp()));
    SER("ts", print_value(Timestamp(5, 7)));
    SER("ts neg", print_value(Timestamp(-5, -7)));
    SER("ts big", print_value(Timestamp(-9223372036854775807LL, -999999999)));
    SER("oid", print_value(ObjectId("000123450000ffbeef91906c")));
    SER("oid0", print_value(ObjectId()));
    SER("uuid", print_value(UUID("3b241101-e2bb-4255-8caf-4136c566a962")));
    SER("uuid0", print_value(UUID()));
    SER("objkey null", print_value(ObjKey()));
    SER("objkey 0", print_value(ObjKey(0)));
    SER("objkey", print_value(ObjKey(123456789)));
    SER("objkey neg", print_value(ObjKey(-2)));
    for (DataType t : {type_Int, type_String, type_Timestamp, type_Link, type_Mixed, type_TypedLink})
        SER("typeof", print_value(TypeOfValue(t)));
    SER("typeof tags", print_value(TypeOfValue(std::string_view("numeric"))));
    SER("typeof numeric", print_value(TypeOfValue(int64_t(TypeOfValue::Numeric))));
    SER("typeof collection", print_value(TypeOfValue(int64_t(TypeOfValue::Collection))));
    {
        std::string (*geo_print)(const Geospatial&) = &print_value<const Geospatial&>;
        Geospatial geo(GeoPoint{12.5, -3.25});
        SER("geo", geo_print(geo));
    }
    {
        // Mixed::to_string(max_size): string and binary text, under the allocation logger.
        const std::string texts[] = {"", "short", std::string(13, 's'), std::string(14, 't'), std::string(29, 'u'),
                                     std::string(40, 'v'), std::string(79, 'w'), std::string(80, 'x'),
                                     std::string(81, 'y'), std::string(300, 'z')};
        for (auto& t : texts) {
            for (size_t max : {size_t(0), size_t(10), size_t(80), size_t(200)}) {
                SER("mixed str", Mixed(StringData(t)).to_string(max));
                SER("mixed bin", Mixed(BinaryData(t.data(), t.size())).to_string(max));
            }
        }
        // Bytes >= 0x80 read before hex_chars (layout-dependent in the oracle): not compared.
        const char raw[] = "\x00\x01\x7f\x10\x2b\x4d\x6f\x0a";
        SER("mixed bin low", Mixed(BinaryData(raw, 8)).to_string(100));
    }
    SER("link null", print_value(ObjLink(), nullptr));
    SER("link nogroup", print_value(ObjLink(TableKey(5), ObjKey(3)), nullptr));
    SER("link nullkey", print_value(ObjLink(TableKey(5), ObjKey()), nullptr));

    char tmpl[] = "/tmp/unwind_serXXXXXX";
    std::string dir = mkdtemp(tmpl);
    std::string path = dir + "/s.realm";
    {
        auto db = DB::create(make_in_realm_history(), path);
        auto wt = db->start_write();
        auto person = wt->add_table_with_primary_key("class_Person", type_String, "name");
        auto dog = wt->add_table("class_Dog");
        auto num = wt->add_table_with_primary_key("class_Num", type_Int, "id");
        auto plain = wt->add_table("plain");
        auto c_x = person->add_column(type_Int, "$x");
        person->add_column(type_Int, "$y");
        auto c_ws = person->add_column(type_Int, "white space here and long enough");
        auto c_ctl = person->add_column(type_Int, "a\tb\nc\rd");
        auto c_sh = person->add_column(type_Int, "s n");
        auto c_lead = person->add_column(type_Int, " lead");
        auto c_long = person->add_column(type_Int, "averyveryverylongcolumnname one");
        auto c_name = person->get_column_key("name");
        auto c_friend = person->add_column(*person, "friend");
        auto c_owner = dog->add_column(*person, "owner");
        auto c_dogname = dog->add_column(type_String, "dog name");
        auto c_back = person->get_opposite_column(c_owner);
        auto c_fback = person->get_opposite_column(c_friend);
        auto p1 = person->create_object_with_primary_key("alice");
        auto p2 = person->create_object_with_primary_key("a \"quoted\" pk name");
        auto n1 = num->create_object_with_primary_key(int64_t(-42));
        auto x1 = plain->create_object();
        auto d1 = dog->create_object();
        d1.set(c_owner, p1.get_key());
        Group* g = wt.get();

        SER("link pk", print_value(ObjLink(person->get_key(), p1.get_key()), g));
        SER("link pk quoted", print_value(ObjLink(person->get_key(), p2.get_key()), g));
        SER("link pk int", print_value(ObjLink(num->get_key(), n1.get_key()), g));
        SER("link pk missing", print_value(ObjLink(person->get_key(), ObjKey(999)), g));
        SER("link nopk", print_value(ObjLink(plain->get_key(), x1.get_key()), g));
        SER("link nopk dog", print_value(ObjLink(dog->get_key(), d1.get_key()), g));
        SER("link badtable", print_value(ObjLink(TableKey(12345), ObjKey(1)), g));

        SerialisationState st(g);
        SER("var", st.get_variable_name(person));
        SER("var dog", st.get_variable_name(dog));
        st.subquery_prefix_list = {"$z", "$a"};
        SER("var used", st.get_variable_name(person));
        st.subquery_prefix_list.clear();
        for (char c = 'a'; c <= 'z'; ++c)
            st.subquery_prefix_list.push_back(std::string("$") + c);
        SER("var wrap", st.get_variable_name(person));
        st.subquery_prefix_list.push_back("$xx");
        st.subquery_prefix_list.push_back("$xy");
        SER("var wrap2", st.get_variable_name(person));
        st.subquery_prefix_list.clear();

        for (ColKey c : {c_name, c_x, c_ws, c_ctl, c_sh, c_lead, c_long, c_friend, c_back, c_fback})
            SER("colname", st.get_column_name(person, c));
        SER("colname dog", st.get_column_name(dog, c_dogname));
        SER("colname null", st.get_column_name(person, ColKey()));
        SER("describe", st.describe_column(person, c_ws));
        SER("describe back", st.describe_column(person, c_back));
        SER("describe nulltable", st.describe_column(ConstTableRef(), c_ws));
        SER("describe nullcol", st.describe_column(person, ColKey()));
        st.subquery_prefix_list = {"$x"};
        SER("describe prefix", st.describe_column(person, c_name));
        st.subquery_prefix_list = {"$x", "a prefix that is quite long"};
        SER("describe prefix long", st.describe_column(person, c_long));
        // A prefix of 30+ characters: `prefix + "."` must reserve, not grow twice.
        st.subquery_prefix_list = {"a prefix that is thirty chars!!", "and one that is forty characters long :-)"};
        SER("describe prefix 40", st.describe_column(person, c_name));
        st.subquery_prefix_list = {"a prefix that is thirty chars!!"};
        SER("describe prefix 30", st.describe_column(person, c_name));
        st.subquery_prefix_list.clear();
        SER("backlink name", st.get_backlink_column_name(dog, c_owner));
        SER("backlink self", st.get_backlink_column_name(person, c_friend));
        {
            LinkMap lm(dog, {c_owner});
            SER("columns", st.describe_columns(lm, c_ws));
            SER("columns nullcol", st.describe_columns(lm, ColKey()));
            LinkMap lm2(person, {c_friend, c_friend});
            SER("columns 2", st.describe_columns(lm2, c_long));
            LinkMap lm0(dog, {});
            SER("columns none", st.describe_columns(lm0, c_dogname));
            SER("columns none nullcol", st.describe_columns(lm0, ColKey()));
            st.subquery_prefix_list = {"$y"};
            SER("columns prefix", st.describe_columns(lm, c_name));
            SER("columns prefix none", st.describe_columns(lm0, c_dogname));
            SER("columns prefix only", st.describe_columns(lm0, ColKey()));
            st.subquery_prefix_list.clear();
        }
        SER("expr any", st.describe_expression_type(ExpressionComparisonType::Any));
        SER("expr all", st.describe_expression_type(ExpressionComparisonType::All));
        SER("expr none", st.describe_expression_type(ExpressionComparisonType::None));
        SER("expr nullopt", st.describe_expression_type(std::nullopt));
        SER("expr bad", st.describe_expression_type(ExpressionComparisonType(9)));
        wt->rollback();

        auto rt = db->start_read();
        Group* rg = rt.get();
        TableKey pk = rt->get_table("class_Person") ? rt->get_table("class_Person")->get_key() : TableKey(0);
        rt->close();
        SER("link stale", print_value(ObjLink(pk, ObjKey(0)), rg));
        SER("link stale nullkey", print_value(ObjLink(pk, ObjKey()), rg));
    }
    util::File::try_remove(path);
    util::File::try_remove(path + ".lock");
    util::File::try_remove(path + ".note");
    util::File::try_remove(path + ".management/access_control.control.mx");
    util::File::try_remove(path + ".management/access_control.write.mx");
    util::File::try_remove(path + ".management/access_control.pid.mx");
    rmdir((path + ".management").c_str());
    rmdir(dir.c_str());
}

// impl/copy_replication.cpp: Transaction::copy_to into fresh and into
// pre-populated destinations (embedded objects three levels deep, lists,
// sets, dictionaries, links of every kind, collections nested in Mixed), the
// destination dumped as JSON, the allocations of each copy, and the
// TypeMismatch errors.
static void cr_dump(const char* what, realm::Transaction& t)
{
    std::ostringstream os;
    t.to_json(os);
    std::string s = os.str();
    std::printf("  copy %s: %zu bytes\n%s\n", what, s.size(), s.c_str());
}

static void cr_build_source(realm::Transaction& tr)
{
    using namespace realm;
    auto embedded = tr.add_table("class_Embedded", Table::Type::Embedded);
    auto deep = tr.add_table("class_Deep", Table::Type::Embedded);
    embedded->add_column(type_Float, "float");
    embedded->add_column_dictionary(*embedded, "additional");
    embedded->add_column_list(*deep, "deeps");
    deep->add_column(type_Int, "level");
    deep->add_column(*deep, "below");
    deep->add_column(type_String, "label", true);
    tr.add_table("class_AnotherEmbedded", Table::Type::Embedded);

    auto baas = tr.add_table_with_primary_key("class_Baa", type_Int, "_id");
    auto foos = tr.add_table_with_primary_key("class_Foo", type_String, "_id");
    auto oids = tr.add_table_with_primary_key("class_Oid", type_ObjectId, "_id", true);

    baas->add_column(type_Bool, "bool");
    baas->add_column_list(type_Int, "list");
    baas->add_column_set(type_Int, "set");
    baas->add_column_dictionary(type_Int, "dictionary");
    baas->add_column_dictionary(type_String, "strdict", true, type_String);
    baas->add_column(*embedded, "embedded");
    baas->add_column(type_Mixed, "any", true);
    baas->add_column(*foos, "link");
    baas->add_column(type_Mixed, "mixed_nested_list", true);
    baas->add_column(type_Mixed, "mixed_nested_dictionary", true);
    baas->add_column_set(*foos, "foo_set");
    baas->add_column_dictionary(*foos, "foo_dict");
    baas->add_column_dictionary(*embedded, "emb_dict");
    auto col_int = baas->add_column(type_Int, "indexed_int", true);
    baas->add_search_index(col_int);
    baas->add_column(*oids, "oid_link");

    auto col_str = foos->add_column(type_String, "str");
    foos->add_search_index(col_str);
    foos->add_column_list(*embedded, "list_of_embedded");
    foos->add_column_list(type_Mixed, "list_of_any", true);
    foos->add_column_list(*baas, "link_list");
    foos->add_column_set(type_Mixed, "mixed_set", true);
    oids->add_column(type_Timestamp, "when");

    auto oid1 = oids->create_object_with_primary_key(ObjectId("0123456789abcdef01234567"));
    oid1.set("when", Timestamp(12, 34));
    oids->create_object_with_primary_key(Mixed());

    auto foo = foos->create_object_with_primary_key("123").set("str", "Hello");
    auto children = foo.get_linklist("list_of_embedded");
    children.create_and_insert_linked_object(0).set("float", 10.f);
    auto c1 = children.create_and_insert_linked_object(1);
    c1.set("float", 20.f);
    auto deeps = c1.get_linklist("deeps");
    for (int i = 0; i < 3; ++i) {
        auto d = deeps.create_and_insert_linked_object(i);
        d.set("level", int64_t(i));
        auto below = d.create_and_set_linked_object(deep->get_column_key("below"));
        below.set("level", int64_t(10 + i)).set("label", "below");
        below.create_and_set_linked_object(deep->get_column_key("below")).set("level", int64_t(100 + i));
    }
    foo.get_set<Mixed>("mixed_set").insert(Mixed(1));
    foo.get_set<Mixed>("mixed_set").insert(Mixed("two"));

    auto baa = baas->create_object_with_primary_key(999);
    baa.set("link", foo.get_key());
    baa.set("oid_link", oid1.get_key());
    baa.set(col_int, int64_t(-5));
    auto obj = baa.create_and_set_linked_object(baas->get_column_key("embedded"));
    obj.set("float", 42.f);
    auto additional = obj.get_dictionary("additional");
    additional.create_and_insert_linked_object("One").set("float", 1.f);
    auto two = additional.create_and_insert_linked_object("Two");
    two.set("float", 2.f);
    two.get_dictionary("additional").create_and_insert_linked_object("TwoTwo").set("float", 22.f);
    additional.create_and_insert_linked_object("Three").set("float", 3.f);
    auto ed = baa.get_dictionary("emb_dict");
    ed.create_and_insert_linked_object("e1").set("float", 5.f);
    ed.create_and_insert_linked_object("e2").get_linklist("deeps").create_and_insert_linked_object(0).set(
        "level", int64_t(7));

    foo.get_linklist("link_list").add(baa.get_key());

    auto list = baa.get_list<Int>("list");
    for (int i = 1; i <= 3; ++i)
        list.add(i);
    auto set = baa.get_set<Int>("set");
    for (int i = 4; i <= 6; ++i)
        set.insert(i);
    auto dict = baa.get_dictionary("dictionary");
    dict.insert("key7", 7);
    dict.insert("key8", 8);
    dict.insert("key9", 9);
    auto sdict = baa.get_dictionary("strdict");
    sdict.insert("a", "alpha");
    sdict.insert("n", Mixed());

    auto col_key_mixed_list = baas->get_column_key("mixed_nested_list");
    baa.set_collection(col_key_mixed_list, CollectionType::List);
    auto any_nested_list = baa.get_collection_ptr(col_key_mixed_list);
    any_nested_list->insert_collection(0, CollectionType::List);
    any_nested_list->insert_collection(1, CollectionType::Dictionary);
    auto nested_list1 = any_nested_list->get_list(0);
    nested_list1->add(1);
    nested_list1->add(2);
    nested_list1->add(3);
    auto nested_dict1 = any_nested_list->get_dictionary(1);
    nested_dict1->insert("test", 10);
    nested_dict1->insert("test", "test");

    auto col_key_mixed_dict = baas->get_column_key("mixed_nested_dictionary");
    baa.set_collection(col_key_mixed_dict, CollectionType::Dictionary);
    auto any_nested_dict = baa.get_collection_ptr(col_key_mixed_dict);
    any_nested_dict->insert_collection("List", CollectionType::List);
    any_nested_dict->insert_collection("Dict", CollectionType::Dictionary);
    any_nested_dict->get_list("List")->add(1);
    any_nested_dict->get_list("List")->add(2);
    any_nested_dict->get_dictionary("Dict")->insert("test", 10);

    auto baa1 = baas->create_object_with_primary_key(666).set("link", foo.get_key());
    obj = baa1.create_and_set_linked_object(baas->get_column_key("embedded"));
    obj.get_dictionary("additional").create_and_insert_linked_object("Item").set("float", 100.f);
    obj.set("float", 35.f);
    auto foo2 = foos->create_object_with_primary_key("456");
    auto any_list = foo2.get_list<Mixed>("list_of_any");
    any_list.add(Mixed(baa1.get_link()));
    any_list.add(Mixed(foo2.get_link()));
    any_list.add(Mixed(oid1.get_link()));
    any_list.add(Mixed("text"));
    auto foo3 = foos->create_object_with_primary_key("789");
    baa1.set("any", Mixed(foo3.get_link()));
    baa.set("bool", true);
    baa.get_linkset(baas->get_column_key("foo_set")).insert(foo2.get_key());
    baa.get_linkset(baas->get_column_key("foo_set")).insert(foo3.get_key());
    baa.get_dictionary("foo_dict").insert("f", foo2.get_key());
    baa.get_dictionary("foo_dict").insert("g", Mixed());
    for (int i = 0; i < 4; ++i)
        baas->create_object_with_primary_key(int64_t(1000 + i)).set("bool", i % 3 == 0);
}

static void cr_copy(const char* what, const std::shared_ptr<realm::Transaction>& src,
                    const std::shared_ptr<realm::DB>& db2, bool allocs)
{
    auto dest = db2->start_write();
    try {
        if (allocs)
            alloc_begin();
        src->copy_to(dest);
        if (allocs)
            alloc_end(what);
        cr_dump(what, *dest);
        dest->commit();
    }
    catch (const realm::Exception& e) {
        if (allocs)
            alloc_end(what);
        std::printf("  copy %s threw %d: %s\n", what, int(e.code()), e.what());
    }
}


// --- util/logger.cpp ---
// LogCategory::m_children's offset (layout.rs LogCategory_m_children).
static constexpr size_t offsetof_children()
{
    return 48;
}
static std::string lg_children(const realm::util::LogCategory& c)
{
    // m_children is private: read the std::vector<LogCategory*> in place.
    const char* base = reinterpret_cast<const char*>(&c) + offsetof_children();
    realm::util::LogCategory* const* b;
    realm::util::LogCategory* const* e;
    realm::util::LogCategory* const* cap;
    std::memcpy(&b, base, 8);
    std::memcpy(&e, base + 8, 8);
    std::memcpy(&cap, base + 16, 8);
    std::string r = "[";
    for (auto p = b; p != e; ++p)
        r += (*p)->get_name() + ",";
    return r + "] cap=" + std::to_string(cap - b);
}
static void lg_print_cat(const realm::util::LogCategory& c)
{
    std::size_t idx;
    std::memcpy(&idx, &c, 8);
    std::printf("    %s idx=%zu cap=%zu level=%d children=%s\n", c.get_name().c_str(), idx, c.get_name().capacity(),
                int(c.get_default_level_threshold()), lg_children(c).c_str());
}
struct LgPeek : realm::util::Logger {
    using realm::util::Logger::get_level_prefix;
    static std::string thresholds(const realm::util::Logger& l)
    {
        std::string r;
        for (size_t i = 0; i < realm::util::LogCategory::nb_categories; ++i)
            r += std::to_string(int(realm::util::Logger::get_level_threshold(l, i))) + " ";
        return r;
    }
};
// A recording logger: its do_log is the probe's own, so it shows what the
// ported loggers pass down.
struct LgRecorder : realm::util::Logger {
    std::string log;
    void do_log(const realm::util::LogCategory& c, Level l, const std::string& m) override
    {
        log += "[" + c.get_name() + "|" + std::to_string(int(l)) + "|" + m + "]";
    }
};

void logger_checks()
{
    using namespace realm::util;
    std::printf("logger:\n");
    std::printf("  startup allocs: %s\n", g_startup_allocs.c_str());
    std::printf("  nb=%zu\n", LogCategory::nb_categories);
    for (const char* n : {"Realm", "Realm.Storage", "Realm.Storage.Transaction", "Realm.Storage.Query",
                          "Realm.Storage.Object", "Realm.Storage.Notification", "Realm.Sync", "Realm.Sync.Client",
                          "Realm.Sync.Client.Session", "Realm.Sync.Client.Changeset", "Realm.Sync.Client.Network",
                          "Realm.Sync.Client.Reset", "Realm.Sync.Server", "Realm.App", "Realm.SDK"})
        lg_print_cat(LogCategory::get_category(n));
    std::printf("  addresses: %d %d %d\n", &LogCategory::get_category("Realm") == &LogCategory::realm,
                &LogCategory::get_category("Realm.SDK") == &LogCategory::sdk,
                &LogCategory::get_category("Realm.Sync.Client.Reset") == &LogCategory::reset);
    {
        alloc_begin();
        auto names = LogCategory::get_category_names();
        alloc_end("get_category_names");
        std::string r;
        for (auto n : names)
            r += std::string(n) + ";";
        std::printf("  names(%zu cap %zu): %s\n", names.size(), names.capacity(), r.c_str());
    }
    for (const char* n : {"", "Realm.", "realm", "Realm.Storage.Transactions", "Realm.Storag", "Realm.SDKs", "Z"}) {
        try {
            LogCategory::get_category(n);
            std::printf("  get_category(%s): found\n", n);
        }
        catch (const std::out_of_range& e) {
            std::printf("  get_category(%s): out_of_range %s\n", n, e.what());
        }
    }
    // New categories (placement-constructed; they stay in the global map).
    // They hang off each other, never off the built-in categories: a child
    // of those would be reached by set_*_level_threshold recursions and its
    // index (>= nb_categories) would write past every logger's thresholds.
    {
        alignas(LogCategory) static unsigned char buf[9][sizeof(LogCategory)];
        static const std::string long_name(40, 'L');
        LogCategory* made[9];
        auto make = [&](int i, const char* name, LogCategory* parent) {
            alloc_begin();
            made[i] = new (buf[i]) LogCategory(name, parent);
            alloc_end(name);
            lg_print_cat(*made[i]);
        };
        make(0, "Realm", nullptr);                         // duplicate key: node freed
        make(1, "P", made[0]);                             // "Realm.P": all local
        make(2, "Storage.Transaction", made[0]);           // 25 chars, duplicate key
        make(3, "Probe", made[2]);                         // parent 25 chars: reserve -> 30
        make(4, "ProbeChildNameThatIsLong", made[3]);      // reserve 32, append past it
        make(5, long_name.c_str(), nullptr);               // no parent, 40 chars
        make(6, "Kid", nullptr);                           // short, no parent
        make(7, "Aa", made[0]);                            // third child: vector 2 -> 4
        make(8, "", made[6]);                              // empty name: "Kid."
        for (int i : {0, 2, 3, 6})
            lg_print_cat(*made[i]);
        for (const char* n : {"Realm", "Realm.Storage.Transaction"})
            lg_print_cat(LogCategory::get_category(n));
        auto names = LogCategory::get_category_names();
        std::string r;
        for (auto n : names)
            r += std::string(n) + ";";
        std::printf("  names after (%zu): %s\n", names.size(), r.c_str());
        std::printf("  dup maps to original: %d %d\n", &LogCategory::get_category("Realm") == &LogCategory::realm,
                    &LogCategory::get_category("Realm.Storage.Transaction") == &LogCategory::transaction);
        std::printf("  get new: %d %d %d\n", &LogCategory::get_category("Realm.Storage.Transaction.Probe") == made[3],
                    &LogCategory::get_category(long_name) == made[5], &LogCategory::get_category("Kid.") == made[8]);
    }
    // Levels, prefixes.
    for (int l = 0; l <= 10; ++l) {
        auto sv = Logger::level_to_string(Logger::Level(l));
        const char* pre = LgPeek::get_level_prefix(Logger::Level(l));
        std::printf("  level %d: '%.*s' (%zu) prefix '%s'\n", l, int(sv.size()), sv.data(), sv.size(), pre);
    }
    // StreamLogger / PrefixLogger / ThreadSafeLogger / LocalThresholdLogger.
    {
        std::ostringstream oss;
        alloc_begin();
        auto base = std::make_shared<StreamLogger>(oss);
        alloc_end("make_shared StreamLogger");
        std::printf("  stream thresholds: %s\n", LgPeek::thresholds(*base).c_str());
        base->set_level_threshold(Logger::Level::all);
        LogCategory::sync.set_level_threshold(base.get(), Logger::Level::error);
        std::printf("  after set: %s\n", LgPeek::thresholds(*base).c_str());
        for (int l = 0; l <= 8; ++l)
            base->log(LogCategory::storage, Logger::Level(l), "msg %1", l);
        base->log(LogCategory::client, Logger::Level::warn, "client warn");
        base->log(LogCategory::client, Logger::Level::fatal, "client fatal");
        std::printf("  stream out: \"%s\"\n", oss.str().c_str());
        oss.str("");

        std::shared_ptr<Logger> sbase = base;
        for (const char* pre : {"p: ", "a-prefix-of-20-chars", "pp"}) {
            for (const char* m : {"x", "a message that is longer", "0123456789abc"}) {
                alloc_begin();
                auto pl = std::make_unique<PrefixLogger>(pre, sbase);
                pl->log(LogCategory::storage, Logger::Level::info, m);
                PrefixLogger pl2("second ", *pl);
                pl2.log(LogCategory::storage, Logger::Level::error, m);
                pl.reset();
                alloc_end("prefix");
            }
        }
        {
            PrefixLogger pc(LogCategory::query, "cat: ", sbase);
            pc.info("default category %1", 1);
        }
        std::printf("  prefix out: \"%s\"\n", oss.str().c_str());
        oss.str("");

        alloc_begin();
        {
            auto ts = std::make_unique<ThreadSafeLogger>(sbase);
            ts->log(LogCategory::object, Logger::Level::warn, "thread safe %1", "w");
            std::unique_ptr<Logger> tsl(ts.release());
            tsl->log(LogCategory::object, Logger::Level::info, "via base");
        }
        alloc_end("threadsafe");
        alloc_begin();
        {
            auto lt = std::make_unique<LocalThresholdLogger>(sbase, Logger::Level::off);
            lt->log(LogCategory::storage, Logger::Level::fatal, "local off");
            lt->set_level_threshold(Logger::Level::trace);
            lt->log(LogCategory::storage, Logger::Level::fatal, "local trace");
            LocalThresholdLogger lt2(sbase);
            lt2.log(LogCategory::storage, Logger::Level::warn, "local default");
            std::printf("  local thresholds: %s | %s\n", LgPeek::thresholds(*lt).c_str(),
                        LgPeek::thresholds(lt2).c_str());
        }
        alloc_end("localthreshold");
        std::printf("  chained out: \"%s\"\n", oss.str().c_str());

        auto rec = std::make_shared<LgRecorder>();
        rec->set_level_threshold(Logger::Level::all);
        std::shared_ptr<Logger> srec = rec;
        PrefixLogger(">", srec).log(LogCategory::app, Logger::Level::debug, "r%1", 1);
        ThreadSafeLogger(srec).log(LogCategory::sdk, Logger::Level::trace, "t");
        LocalThresholdLogger(srec, Logger::Level::all).log(LogCategory::reset, Logger::Level::detail, "l");
        std::printf("  recorder: %s\n", rec->log.c_str());

        std::unique_ptr<Logger> asbase(new StreamLogger(oss));
        std::printf("  rtti: %s %s %s %d %d\n", typeid(*asbase).name(), typeid(PrefixLogger).name(),
                    typeid(LocalThresholdLogger).name(), dynamic_cast<StreamLogger*>(asbase.get()) != nullptr,
                    dynamic_cast<PrefixLogger*>(asbase.get()) != nullptr);
        alloc_begin();
        asbase.reset();
        alloc_end("delete StreamLogger via base");
    }
    // The default logger and the default thresholds.
    {
        std::shared_ptr<Logger> orig = Logger::get_default_logger();
        std::printf("  default: %s thresholds %s\n", orig ? typeid(*orig).name() : "null",
                    orig ? LgPeek::thresholds(*orig).c_str() : "");
        std::ostringstream oss;
        auto sl = std::make_shared<StreamLogger>(oss);
        Logger::set_default_logger(sl);
        std::printf("  set: same=%d use=%ld\n", Logger::get_default_logger().get() == sl.get(), sl.use_count());
        LogCategory::storage.set_default_level_threshold(Logger::Level::debug);
        std::printf("  storage->debug: default %s | sl %s | levels %d %d %d\n",
                    LgPeek::thresholds(*Logger::get_default_logger()).c_str(), LgPeek::thresholds(*sl).c_str(),
                    int(LogCategory::storage.get_default_level_threshold()),
                    int(LogCategory::query.get_default_level_threshold()),
                    int(LogCategory::sync.get_default_level_threshold()));
        Logger::get_default_logger()->log(LogCategory::query, Logger::Level::debug, "dq");
        std::printf("  default out: \"%s\"\n", oss.str().c_str());
        Logger::set_default_logger(nullptr);
        std::printf("  set null: use=%ld\n", sl.use_count());
        LogCategory::realm.set_default_level_threshold(Logger::Level::warn);
        alloc_begin();
        auto& fresh = Logger::get_default_logger();
        alloc_end("get_default_logger fresh");
        std::printf("  fresh: %s thresholds %s use=%ld deleter=%d\n", typeid(*fresh).name(),
                    LgPeek::thresholds(*fresh).c_str(), fresh.use_count(),
                    std::get_deleter<std::default_delete<StderrLogger>>(fresh) != nullptr);
        alloc_begin();
        auto& again = Logger::get_default_logger();
        alloc_end("get_default_logger again");
        std::printf("  again same: %d\n", &again == &fresh);
        report_terminate_full("stderr logger", [] {
            auto& d = Logger::get_default_logger();
            d->log(LogCategory::storage, Logger::Level::error, "to stderr %1", 42);
            d->log(LogCategory::sync, Logger::Level::fatal, "fatal");
            d->log(LogCategory::app, Logger::Level::warn, "warn");
            d->log(LogCategory::realm, Logger::Level::info, "info suppressed");
            StderrLogger s2(Logger::Level::all);
            s2.log(LogCategory::sdk, Logger::Level::trace, "trace line");
            std::cerr.width(5);
            s2.log(LogCategory::sdk, Logger::Level::detail, "with width");
        });
        LogCategory::realm.set_default_level_threshold(Logger::Level::info);
        alloc_begin();
        Logger::set_default_logger(orig);
        alloc_end("restore default");
        std::printf("  restored: %d thresholds %s\n", Logger::get_default_logger() == orig,
                    LgPeek::thresholds(*orig).c_str());
    }
}

void copy_replication_checks()
{
    using namespace realm;
    std::printf("copy_replication:\n");
    char tmpl[] = "/tmp/unwind_crXXXXXX";
    std::string dir = mkdtemp(tmpl);
    auto db1 = DB::create(make_in_realm_history(), dir + "/src.realm");
    auto tr = db1->start_write();
    cr_build_source(*tr);
    tr->commit_and_continue_as_read();
    cr_dump("source", *tr);
    {
        // Into an empty realm, twice (the second copy finds every class and
        // object already there).
        auto db2 = DB::create(make_in_realm_history(), dir + "/fresh.realm");
        cr_copy("fresh", tr, db2, true);
        cr_copy("again", tr, db2, true);
        // The callbacks called directly, each on an embedded object that is
        // not the current one: sync() walks down from its owner with
        // Obj::traverse_path (through links, lists and dictionaries).
        auto dest = db2->start_write();
        alloc_begin();
        {
            _impl::CopyReplication repl(dest);
            auto bump = [&](const char* table, const char* col, bool is_float) {
                auto t = tr->get_table(table);
                auto ck = t->get_column_key(col);
                int i = 0;
                for (auto o : *t) {
                    Mixed v = is_float ? Mixed(float(500 + i)) : Mixed(int64_t(500 + i));
                    repl.set(t.unchecked_ptr(), ck, o.get_key(), v, _impl::instr_Set);
                    ++i;
                }
            };
            bump("class_Deep", "level", false);
            bump("class_Embedded", "float", true);
            bump("class_Deep", "level", false);
        }
        alloc_end("direct");
        cr_dump("direct", *dest);
        dest->commit();
    }
    {
        // Into a realm with part of the schema (other column order) and some
        // objects already present.
        auto db2 = DB::create(make_in_realm_history(), dir + "/partial.realm");
        {
            auto wt = db2->start_write();
            auto embedded = wt->add_table("class_Embedded", Table::Type::Embedded);
            embedded->add_column(type_Float, "float");
            embedded->add_column_dictionary(*embedded, "additional");
            auto baas = wt->add_table_with_primary_key("class_Baa", type_Int, "_id");
            baas->add_column(*embedded, "embedded");
            baas->add_column(type_Int, "extra");
            auto foos = wt->add_table_with_primary_key("class_Foo", type_String, "_id");
            foos->add_column_list(type_Mixed, "list_of_any", true);
            baas->create_object_with_primary_key(333);
            auto baa = baas->create_object_with_primary_key(666);
            auto obj = baa.create_and_set_linked_object(baas->get_column_key("embedded"));
            obj.set("float", 99.f);
            obj.get_dictionary("additional").create_and_insert_linked_object("Item").set("float", 200.f);
            foos->create_object_with_primary_key("789").get_list<Mixed>("list_of_any").add(Mixed(baa.get_link()));
            wt->commit();
        }
        cr_copy("partial", tr, db2, true);
    }
    struct Bad {
        const char* what;
        void (*setup)(Transaction&);
    };
    const Bad bad[] = {
        {"embedded class exists as top-level",
         [](Transaction& wt) {
             wt.add_table("class_Embedded");
         }},
        {"top-level class exists as embedded",
         [](Transaction& wt) {
             wt.add_table("class_Foo", Table::Type::Embedded);
         }},
        {"pk type differs",
         [](Transaction& wt) {
             wt.add_table_with_primary_key("class_Baa", type_String, "_id");
         }},
        {"pk name differs",
         [](Transaction& wt) {
             wt.add_table_with_primary_key("class_Baa", type_Int, "id");
         }},
        {"pk name longer",
         [](Transaction& wt) {
             wt.add_table_with_primary_key("class_Baa", type_Int, "_idx");
         }},
        {"no pk",
         [](Transaction& wt) {
             wt.add_table("class_Baa");
         }},
        {"property type differs",
         [](Transaction& wt) {
             wt.add_table_with_primary_key("class_Foo", type_String, "_id")->add_column(type_Int, "str");
         }},
        {"property nullability differs",
         [](Transaction& wt) {
             wt.add_table_with_primary_key("class_Foo", type_String, "_id")->add_column(type_String, "str", true);
         }},
        {"property collection differs",
         [](Transaction& wt) {
             wt.add_table_with_primary_key("class_Baa", type_Int, "_id")->add_column_set(type_Int, "list");
         }},
        {"embedded property differs",
         [](Transaction& wt) {
             wt.add_table("class_Deep", Table::Type::Embedded)->add_column(type_Double, "level");
         }},
    };
    int n = 0;
    for (auto& b : bad) {
        auto db2 = DB::create(make_in_realm_history(), dir + "/bad" + std::to_string(n++) + ".realm");
        {
            auto wt = db2->start_write();
            b.setup(*wt);
            wt->commit();
        }
        cr_copy(b.what, tr, db2, true);
    }
    tr->end_read();
    tr.reset();
    db1.reset();
    std::vector<std::string> names{"src", "fresh", "partial"};
    for (int i = 0; i < n; ++i)
        names.push_back("bad" + std::to_string(i));
    for (auto& name : names) {
        std::string path = dir + "/" + name + ".realm";
        util::File::try_remove(path);
        util::File::try_remove(path + ".lock");
        util::File::try_remove(path + ".note");
        util::File::try_remove(path + ".management/access_control.control.mx");
        util::File::try_remove(path + ".management/access_control.write.mx");
        util::File::try_remove(path + ".management/access_control.pid.mx");
        rmdir((path + ".management").c_str());
    }
    rmdir(dir.c_str());
}

// table_view.cpp: aggregates per column type, descriptors, sync, handover,
// backlink / collection / sorted views, and the error paths that throw
// through the Rust frames.
static std::string tv_opt(const std::optional<realm::Mixed>& m)
{
    if (!m)
        return "none";
    std::ostringstream os;
    os << *m;
    return os.str();
}

static std::string tv_keys(const realm::TableView& tv)
{
    std::string s = "[";
    for (size_t i = 0; i < tv.size(); ++i)
        s += (i ? "," : "") + std::to_string(tv.get_key(i).value);
    return s + "]";
}

static void tv_aggregates(const char* what, realm::TableView& tv, realm::TableRef t)
{
    using namespace realm;
    std::printf("  %s: size=%zu keys=%s\n", what, tv.size(), tv_keys(tv).c_str());
    for (auto ck : t->get_column_keys()) {
        if (ck.get_type() == col_type_Link || ck.get_type() == col_type_String || ck.is_collection())
            continue;
        ObjKey kmin, kmax;
        size_t n = 99;
        auto mn = tv.min(ck, &kmin);
        auto mx = tv.max(ck, &kmax);
        auto sm = tv.sum(ck);
        auto av = tv.avg(ck, &n);
        std::printf("    %s: min=%s@%lld max=%s@%lld sum=%s avg=%s n=%zu\n", t->get_column_name(ck).data(),
                    tv_opt(mn).c_str(), (long long)kmin.value, tv_opt(mx).c_str(), (long long)kmax.value,
                    tv_opt(sm).c_str(), tv_opt(av).c_str(), n);
    }
}

static void set_print(const char* label, const realm::SetBase& s)
{
    std::printf("  %s size=%zu:", label, s.size());
    for (size_t i = 0; i < s.size(); ++i) {
        std::ostringstream os;
        os << s.get_any(i);
        std::printf(" %s", os.str().c_str());
    }
    std::printf("\n");
}

static void set_json(const char* label, const realm::CollectionBase& s, realm::JSONOutputMode mode)
{
    std::ostringstream os;
    s.to_json(os, mode, [&](const realm::Mixed& m) { os << "<link " << m << ">"; });
    std::printf("  %s json: %s\n", label, os.str().c_str());
}

void set_checks()
{
    using namespace realm;
    std::printf("set:\n");
    char tmpl[] = "/tmp/unwind_setXXXXXX";
    std::string dir = mkdtemp(tmpl);
    auto db = DB::create(make_in_realm_history(), dir + "/set.realm");
    auto tr = db->start_write();
    auto t = tr->add_table("class_T");
    auto ci = t->add_column(type_Int, "i");
    auto u = tr->add_table("class_U");
    auto cm = u->add_column_set(type_Mixed, "m", true);
    auto cm2 = u->add_column_set(type_Mixed, "m2", true);
    auto cls = u->add_column_set(*t, "ls");
    auto cls2 = u->add_column_set(*t, "ls2");
    auto cs = u->add_column_set(type_String, "s", true);
    auto cs2 = u->add_column_set(type_String, "s2", true);
    std::vector<ObjKey> keys;
    for (int i = 0; i < 10; ++i) {
        auto o = t->create_object();
        o.set(ci, int64_t(i * 3 % 7));
        keys.push_back(o.get_key());
    }
    auto uo = u->create_object();
    auto uo2 = u->create_object();
    {
        auto m = uo.get_set<Mixed>(cm);
        alloc_begin();
        m.insert(Mixed(int64_t(5)));
        m.insert(Mixed("a string that is longer than sixteen"));
        m.insert(Mixed(2.5));
        m.insert(Mixed());
        m.insert(Mixed(ObjLink(t->get_key(), keys[2])));
        m.insert(Mixed(ObjLink(t->get_key(), keys[4])));
        m.insert(Mixed(int64_t(5)));
        m.insert(Mixed(BinaryData("bin", 3)));
        alloc_end("set<mixed> insert");
        set_print("mixed", m);
        set_json("mixed", m, output_mode_json);
        set_json("mixed xjson", m, output_mode_xjson);
        std::printf("  backlinks of T[2]: %zu\n", t->get_object(keys[2]).get_backlink_count());
        alloc_begin();
        m.erase(Mixed(ObjLink(t->get_key(), keys[2])));
        m.erase(Mixed(2.5));
        m.erase(Mixed("absent"));
        alloc_end("set<mixed> erase");
        set_print("mixed", m);
        std::printf("  backlinks of T[2]: %zu\n", t->get_object(keys[2]).get_backlink_count());
        auto m2 = uo.get_set<Mixed>(cm2);
        m2.insert(Mixed(int64_t(5)));
        m2.insert(Mixed(int64_t(7)));
        m2.insert(Mixed());
        std::printf("  subset=%d superset=%d strict_sub=%d strict_sup=%d intersects=%d equals=%d\n",
                    m2.is_subset_of(m), m2.is_superset_of(m), m2.is_strict_subset_of(m),
                    m2.is_strict_superset_of(m), m2.intersects(m), m2.set_equals(m));
        alloc_begin();
        m2.assign_union(m);
        alloc_end("set<mixed> union");
        set_print("union", m2);
        alloc_begin();
        m2.assign_difference(m);
        alloc_end("set<mixed> difference");
        set_print("difference", m2);
        m2.insert(Mixed(int64_t(5)));
        alloc_begin();
        m2.assign_symmetric_difference(m);
        alloc_end("set<mixed> symmetric difference");
        set_print("symmetric", m2);
        alloc_begin();
        m2.assign_intersection(m);
        alloc_end("set<mixed> intersection");
        set_print("intersection", m2);
        alloc_begin();
        m.clear();
        alloc_end("set<mixed> clear");
        set_print("cleared", m);
        std::printf("  backlinks of T[4]: %zu\n", t->get_object(keys[4]).get_backlink_count());
    }
    {
        auto ls = uo.get_linkset(cls);
        alloc_begin();
        for (int i : {3, 1, 7, 1, 5, 9})
            ls.insert(keys[i]);
        alloc_end("linkset insert");
        set_print("links", ls);
        set_json("links", ls, output_mode_json);
        auto ls2 = uo2.get_linkset(cls2);
        for (int i : {1, 2, 3})
            ls2.insert(keys[i]);
        std::printf("  ls2 subset=%d intersects=%d\n", ls2.is_subset_of(ls), ls2.intersects(ls));
        ls.erase(keys[7]);
        set_print("links after erase", ls);
        alloc_begin();
        ls.remove_target_row(0);
        alloc_end("linkset remove_target_row");
        std::printf("  T size after remove_target_row: %zu\n", t->size());
        set_print("links", ls);
        set_print("ls2", ls2);
        alloc_begin();
        ls.remove_all_target_rows();
        alloc_end("linkset remove_all_target_rows");
        std::printf("  T size after remove_all_target_rows: %zu\n", t->size());
        set_print("ls2", ls2);
        ls2.clear();
    }
    {
        auto s = uo.get_set<String>(cs);
        auto s2 = uo.get_set<String>(cs2);
        for (auto v : {"pear", "apple", "fig", "a much longer string value here"})
            s.insert(v);
        s.insert(StringData());
        for (auto v : {"fig", "kiwi"})
            s2.insert(v);
        alloc_begin();
        s2.assign_union(s);
        alloc_end("set<string> union");
        set_print("strings", s2);
        set_json("strings", s2, output_mode_json);
        s2.assign_intersection(s);
        set_print("string intersection", s2);
    }
    tr->rollback();
    tr.reset();
    db->close();
    db.reset();
    std::filesystem::remove_all(dir);
}

static void sd_show(const char* label, const realm::TableView& tv)
{
    std::printf("  %s n=%zu:%s\n", label, tv.size(), tv_keys(tv).c_str());
}

template <class F>
static void sd_try(const char* label, F f)
{
    try {
        f();
        std::printf("  %s: no throw\n", label);
    }
    catch (const realm::Exception& e) {
        std::printf("  %s: %s code=%d what=%s\n", label, typeid(e).name(), int(e.code()), e.what());
    }
}

static void coll_q(realm::TableRef t, const char* rql)
{
    try {
        alloc_begin();
        size_t n = t->query(rql).count();
        alloc_end(rql);
        std::printf("  q %-28s -> %zu\n", rql, n);
    }
    catch (const std::exception& e) {
        std::printf("  q %-28s !! %s\n", rql, e.what());
    }
}

template <class F>
static void coll_try(const char* label, F f)
{
    try {
        alloc_begin();
        f();
        alloc_end(label);
        std::printf("  %s: ok\n", label);
    }
    catch (const realm::Exception& e) {
        std::printf("  %s: %s code=%d what=%s\n", label, realm::util::demangle(typeid(e).name()).c_str(),
                    int(e.code()), e.what());
    }
}

void collection_checks()
{
    using namespace realm;
    std::printf("collection:\n");
    char tmpl[] = "/tmp/unwind_collXXXXXX";
    std::string dir = mkdtemp(tmpl);
    auto db = DB::create(make_in_realm_history(), dir + "/coll.realm");
    auto tr = db->start_write();
    auto t = tr->add_table("class_T");
    auto ci = t->add_column(type_Int, "i");
    auto u = tr->add_table("class_U");
    auto cm = u->add_column(type_Mixed, "m", true);
    auto cdm = u->add_column_dictionary(type_Mixed, "dm", true);
    auto cli = u->add_column_list(type_Int, "li");
    auto cll = u->add_column_list(*t, "ll");
    auto cls = u->add_column_set(*t, "ls");
    std::vector<ObjKey> keys;
    for (int i = 0; i < 8; ++i) {
        auto o = t->create_object();
        o.set(ci, int64_t(i * 5 % 7));
        keys.push_back(o.get_key());
    }
    for (int r = 0; r < 4; ++r) {
        auto o = u->create_object();
        o.set_collection(cm, CollectionType::Dictionary);
        auto d = o.get_dictionary_ptr(cm);
        d->insert("a", Mixed(int64_t(r)));
        d->insert("s", Mixed(r % 2 ? "odd one, longer than sixteen" : "even"));
        d->insert("lnk", Mixed(ObjLink(t->get_key(), keys[r * 2])));
        d->insert_collection("l", CollectionType::List);
        auto l = d->get_list("l");
        for (int k = 0; k <= r; ++k)
            l->add(Mixed(int64_t(k + r)));
        d->insert_collection("d", CollectionType::Dictionary);
        auto dd = d->get_dictionary("d");
        dd->insert("x", Mixed(r == 2 ? "two" : "other"));
        if (r == 3) {
            dd->insert_collection("deep", CollectionType::List);
            dd->get_list("deep")->add(Mixed(int64_t(42)));
        }
        auto dm = o.get_dictionary(cdm);
        dm.insert("k" + std::to_string(r), Mixed(int64_t(r * 10)));
        dm.insert("z", Mixed(double(r) / 2));
        for (int k = 0; k < r; ++k)
            dm.insert("w" + std::to_string(k), Mixed(int64_t(k)));
        auto li = o.get_list<int64_t>(cli);
        for (int k = 0; k < r + 1; ++k)
            li.add(k * 3);
    }
    {
        auto o = u->create_object();
        o.set_collection(cm, CollectionType::List);
        auto l = o.get_list_ptr<Mixed>(cm);
        l->add(Mixed(int64_t(7)));
        l->insert_collection(1, CollectionType::Dictionary);
        l->get_dictionary(1)->insert("a", Mixed(int64_t(9)));
        l->add(Mixed(ObjLink(t->get_key(), keys[5])));
    }
    const char* qs[] = {"m.a == 1", "m['a'] > 0", "m.s == 'even'", "m.missing == NULL", "m.l[0] == 3",
                        "m.l[*] == 2", "m.l[FIRST] == 0", "m.l[LAST] == 6", "m.l[5] == 1", "m.l.@size == 2",
                        "m.@size == 5", "m.@keys == 'l'", "m.d.x == 'two'", "m.d.deep[0] == 42",
                        "m.d.@keys == 'deep'", "m[0] == 7", "m[*].a == 9", "m[1].a == 9", "m[*] == 7",
                        "m.lnk.i == 3", "m[2].i == 4", "m.a.b == 1", "dm.k1 == 10", "dm.@keys == 'z'",
                        "dm.z > 0.5", "dm.@size == 2", "dm.@size == 4", "dm.@size > 2", "dm[*] == 20", "m.@type == 'dictionary'",
                        "m.l.@type == 'list'", "m.d.@size == 1", "m[1].@size == 1",
                        "m.d.deep.@size == 1"};
    for (auto q : qs)
        coll_q(u, q);
    auto o0 = u->get_object(0);
    auto li = o0.get_list<int64_t>(cli);
    coll_try("list get oob", [&] { li.get(5); });
    coll_try("list set oob", [&] { li.set(9, 1); });
    coll_try("list insert oob", [&] { li.insert(4, 1); });
    coll_try("list remove oob", [&] { li.remove(3, 4); });
    coll_try("list move oob", [&] { li.move(0, 7); });
    auto o3 = u->get_object(3);
    auto nested = o3.get_dictionary_ptr(cm)->get_list("l");
    coll_try("nested list get oob", [&] { nested->get(17); });
    auto deep = o3.get_dictionary_ptr(cm)->get_dictionary("d")->get_list("deep");
    coll_try("deep list set oob", [&] { deep->set(3, Mixed(int64_t(1))); });
    auto top = u->get_object(4).get_list_ptr<Mixed>(cm);
    coll_try("top mixed list get oob", [&] { top->get(30); });
    coll_try("top mixed list remove oob", [&] { top->remove(3); });
    auto ll = o0.get_linklist(cll);
    for (int k = 0; k < 6; ++k)
        ll.add(keys[k]);
    coll_try("linklist get oob", [&] { ll.get(6); });
    auto ls = o0.get_linkset(cls);
    for (int k = 0; k < 4; ++k)
        ls.insert(keys[k]);
    coll_try("linkset get oob", [&] { ls.get(9); });
    t->invalidate_object(keys[1]);
    t->invalidate_object(keys[3]);
    alloc_begin();
    std::printf("  ll size=%zu:", ll.size());
    for (size_t k = 0; k < ll.size(); ++k)
        std::printf(" %lld", (long long)ll.get(k).value);
    std::printf(" find(k4)=%zu find(k1)=%lld\n", ll.find_first(keys[4]), (long long)ll.find_first(keys[1]));
    ll.remove(1);
    ll.set(0, keys[6]);
    ll.insert(2, keys[7]);
    alloc_end("linklist unresolved");
    std::printf("  ll after size=%zu:", ll.size());
    for (size_t k = 0; k < ll.size(); ++k)
        std::printf(" %lld", (long long)ll.get(k).value);
    std::printf("\n");
    alloc_begin();
    std::printf("  ls size=%zu:", ls.size());
    for (size_t k = 0; k < ls.size(); ++k)
        std::printf(" %lld", (long long)ls.get(k).value);
    ls.erase(keys[0]);
    ls.erase(keys[2]);
    std::printf(" after erase size=%zu\n", ls.size());
    alloc_end("linkset unresolved erase");
    {
        auto raw = o0.get_list<ObjKey>(cll);
        std::printf("  raw ll size=%zu translate:", raw.size());
        for (size_t k = 0; k < 4; ++k)
            std::printf(" %zu", raw.translate_index(k));
        std::printf("\n");
        auto t4 = u->get_object(2).get_linkset(cls);
        t4.insert(keys[2]);
        t4.insert(keys[5]);
        t4.insert(keys[6]);
        t->invalidate_object(keys[5]);
        t->invalidate_object(keys[6]);
        auto rs = u->get_object(2).get_set<ObjKey>(cls);
        alloc_begin();
        std::printf("  raw set size=%zu", rs.size());
        rs.erase(keys[2]);
        rs.erase(keys[5].get_unresolved());
        std::printf(" after erase(tombstone) raw=%zu lnk=%zu", rs.size(), u->get_object(2).get_linkset(cls).size());
        rs.erase(keys[6].get_unresolved());
        std::printf(" after erase(last tombstone) raw=%zu lnk=%zu\n", rs.size(),
                    u->get_object(2).get_linkset(cls).size());
        alloc_end("set erase tombstones");
    }
    coll_q(u, "ll.i > 2");
    coll_q(u, "ll.@size == 5");
    coll_q(u, "ls.@size == 0");
    alloc_begin();
    u->get_object(1).remove();
    alloc_end("remove obj with collections");
    coll_try("stale dictionary", [&] {
        auto d = u->get_object(0).get_dictionary_ptr(cm);
        u->get_object(0).set(cm, Mixed(int64_t(3)));
        std::printf("  stale size=%zu\n", d->size());
    });
    coll_q(u, "m.a == 0");
    tr->rollback();
    tr.reset();
    db->close();
    db.reset();
    std::filesystem::remove_all(dir);
}

void version_checks()
{
    using namespace realm;
    std::printf("version:\n");
    alloc_begin();
    std::string v = Version::get_version();
    alloc_end("get_version");
    std::printf("  get_version=%s cap=%zu\n", v.c_str(), v.capacity());
    StringData e = Version::get_extra();
    std::printf("  extra size=%zu nul=%d\n", e.size(), e.data() ? int(e.data()[0]) : -1);
    const int vs[][3] = {{14, 14, 0}, {14, 14, 1}, {14, 13, 99}, {14, 15, 0}, {13, 99, 99}, {15, 0, 0},
                         {14, 14, -1}, {-1, 0, 0}};
    for (auto& t : vs)
        std::printf("  is_at_least(%d,%d,%d)=%d extra('')=%d extra('a')=%d extra('\\xff')=%d\n", t[0], t[1], t[2],
                    Version::is_at_least(t[0], t[1], t[2]), Version::is_at_least(t[0], t[1], t[2], ""),
                    Version::is_at_least(t[0], t[1], t[2], "a"), Version::is_at_least(t[0], t[1], t[2], "\xff"));
    std::printf("  has_feature debug=%d replication=%d other=%d\n", Version::has_feature(feature_Debug),
                Version::has_feature(feature_Replication), Version::has_feature(Feature(7)));
}

void misc_ext_errors_checks()
{
    using namespace realm;
    std::printf("misc_ext_errors:\n");
    const std::error_category& cat = util::misc_ext_error_category;
    std::printf("  name=%s typeid=%s\n", cat.name(), typeid(cat).name());
    for (int v = -1; v <= 5; ++v) {
        alloc_begin();
        std::string m = cat.message(v);
        alloc_end("message");
        std::printf("  message(%d)=\"%s\" len=%zu cap=%zu\n", v, m.c_str(), m.size(), m.capacity());
    }
    std::error_code ec = util::make_error_code(util::MiscExtErrors::premature_end_of_input);
    std::printf("  ec value=%d same_cat=%d msg=%s\n", ec.value(), &ec.category() == &cat, ec.message().c_str());
    std::error_condition cond = cat.default_error_condition(3);
    std::printf("  cond value=%d same_cat=%d equiv=%d equiv2=%d\n", cond.value(), &cond.category() == &cat,
                cat.equivalent(3, cond), cat.equivalent(ec, 2));
    std::error_code ec2 = util::MiscExtErrors::operation_not_supported;
    std::printf("  ec==ec2 %d ec2==cond %d\n", ec == ec2, ec2 == cond);
    try {
        throw std::system_error(util::make_error_code(util::MiscExtErrors::delim_not_found), "ctx");
    }
    catch (const std::system_error& e) {
        std::printf("  system_error what=%s code=%d\n", e.what(), e.code().value());
    }
    auto p = dynamic_cast<const util::MiscExtErrorCategory*>(&cat);
    std::printf("  dynamic_cast ok=%d\n", p != nullptr);
}

void misc_errors_checks()
{
    using namespace realm;
    std::printf("misc_errors:\n");
    alloc_begin();
    const std::error_category& cat = util::error::misc_error_category();
    alloc_end("first misc_error_category");
    std::printf("  name=%s typeid=%s same=%d\n", cat.name(), typeid(cat).name(),
                &cat == &util::error::misc_error_category());
    for (int v = -1; v <= 3; ++v) {
        alloc_begin();
        std::string m = cat.message(v);
        alloc_end("message");
        std::printf("  message(%d)=\"%s\" len=%zu cap=%zu\n", v, m.c_str(), m.size(), m.capacity());
    }
    std::error_code ec = util::error::make_error_code(util::error::unknown);
    std::printf("  ec value=%d same_cat=%d msg=%s bool=%d\n", ec.value(), &ec.category() == &cat,
                ec.message().c_str(), bool(ec));
    std::error_condition cond = cat.default_error_condition(1);
    std::printf("  cond value=%d same_cat=%d equiv=%d\n", cond.value(), &cond.category() == &cat,
                cat.equivalent(ec, 1));
    try {
        throw std::system_error(util::error::make_error_code(util::error::unknown), "misc");
    }
    catch (const std::system_error& e) {
        std::printf("  system_error what=%s code=%d\n", e.what(), e.code().value());
    }
}

void random_checks()
{
    using namespace realm;
    std::printf("random:\n");
    unsigned prev = 0;
    for (int i = 0; i < 4; ++i) {
        unsigned before = unsigned(std::chrono::system_clock::now().time_since_epoch().count());
        unsigned e1 = 7, e2 = 7, e3 = 7;
        alloc_begin();
        _impl::get_extra_seed_entropy(e1, e2, e3);
        alloc_end("get_extra_seed_entropy");
        unsigned after = unsigned(std::chrono::system_clock::now().time_since_epoch().count());
        std::printf("  call %d: clock_in_window=%d pid_ok=%d counter_step=%u\n", i,
                    unsigned(e1 - before) <= unsigned(after - before), e2 == unsigned(getpid()),
                    i == 0 ? e3 : e3 - prev);
        prev = e3;
    }
    std::mt19937 engine;
    util::seed_prng_nondeterministically(engine);
    std::printf("  seeded engine ok\n");
}

// util/resource_limits.cpp: the probe interposes getrlimit/setrlimit to log
// the resource ids and values, fake a limit, and force failures.
namespace {
bool g_rl_on = false;
int g_rl_fail = 0; // 1 getrlimit, 2 setrlimit
std::string g_rl_log;
} // namespace
extern "C" int getrlimit(__rlimit_resource_t r, struct rlimit* l)
{
    using F = int (*)(__rlimit_resource_t, struct rlimit*);
    static F next = reinterpret_cast<F>(dlsym(RTLD_NEXT, "getrlimit"));
    if (!g_rl_on)
        return next(r, l);
    g_rl_log += "get(" + std::to_string(int(r)) + ") ";
    if (g_rl_fail == 1) {
        errno = EINVAL;
        return -1;
    }
    l->rlim_cur = int(r) == 0 ? 0 : 1000 + int(r);
    l->rlim_max = int(r) == 3 ? RLIM_INFINITY : rlim_t(5000 + int(r));
    return 0;
}
extern "C" int setrlimit(__rlimit_resource_t r, const struct rlimit* l)
{
    using F = int (*)(__rlimit_resource_t, const struct rlimit*);
    static F next = reinterpret_cast<F>(dlsym(RTLD_NEXT, "setrlimit"));
    if (!g_rl_on)
        return next(r, l);
    g_rl_log += "set(" + std::to_string(int(r)) + "," + std::to_string((long long)l->rlim_cur) + "," +
                std::to_string((long long)l->rlim_max) + ") ";
    if (g_rl_fail == 2) {
        errno = EPERM;
        return -1;
    }
    return 0;
}

void resource_limits_checks()
{
    using namespace realm::util;
    std::printf("resource_limits:\n");
    g_rl_on = true;
    for (int r = 0; r <= 7; ++r) {
        g_rl_log.clear();
        Resource res = Resource(r);
        long h = get_hard_rlimit(res), so = get_soft_rlimit(res);
        set_soft_rlimit(res, r == 2 ? -5 : 100 + r);
        std::printf("  res %d: has=%d hard=%ld soft=%ld | %s\n", r, system_has_rlimit(res), h, so, g_rl_log.c_str());
    }
    for (int f = 1; f <= 2; ++f) {
        g_rl_fail = f;
        auto attempt = [&](const char* what, auto fn) {
            g_rl_log.clear();
            try {
                fn();
                std::printf("  fail=%d %s: no exception | %s\n", f, what, g_rl_log.c_str());
            }
            catch (const std::system_error& e) {
                std::printf("  fail=%d %s: code=%d cat=%s what=%s | %s\n", f, what, e.code().value(),
                            e.code().category().name(), e.what(), g_rl_log.c_str());
            }
        };
        attempt("get_hard", [] { (void)get_hard_rlimit(Resource::stack_size); });
        attempt("get_soft", [] { (void)get_soft_rlimit(Resource::num_open_files); });
        attempt("set_soft", [] { set_soft_rlimit(Resource::file_size, 7); });
    }
    g_rl_fail = 0;
    g_rl_on = false;
}

void cli_args_checks()
{
    using namespace realm::util;
    std::printf("cli_args:\n");
    auto run = [](std::vector<const char*> argv) {
        alloc_begin();
        CliArgumentParser parser;
        CliFlag verbose(parser, "verbose", 'v');
        CliFlag help(parser, "help");
        CliArgument count(parser, "count", 'c');
        CliArgument name(parser, "name");
        CliArgument path(parser, "path", 'p');
        std::string line;
        try {
            auto r = parser.parse(int(argv.size()), argv.data());
            line += "prog=" + std::string(r.program_name) + " unmatched=[";
            for (auto u : r.unmatched_arguments)
                line += std::string(u) + "|";
            line += "]";
        }
        catch (const CliParseException& e) {
            line += std::string("CliParseException: ") + e.what();
        }
        line += " verbose=" + std::to_string(bool(verbose)) + " help=" + std::to_string(bool(help));
        for (CliArgument* a : {&count, &name, &path}) {
            line += " " + std::string(a->name()) + "=" + std::to_string(bool(*a));
            if (*a)
                line += "'" + a->as<std::string>() + "'";
        }
        alloc_end("parse");
        std::printf("  %s\n", line.c_str());
    };
    run({"prog"});
    run({"prog", "-v", "--help", "x", "y"});
    run({"prog", "--verbosely", "-vv", "-", "--", "--count=12", "--name", "bob", "-p", "/tmp/a=b"});
    run({"prog", "--count", "7", "--name=", "a", "b", "c", "d", "e", "f", "g", "h", "i"});
    run({"prog", "--name"});
    run({"prog", "-c"});
    run({"prog", "--countdown=3", "-x", "-h"});
    auto as_int = [](const char* v, bool stale) {
        CliArgumentParser parser;
        CliArgument arg(parser, "n");
        const char* argv[] = {"prog", "--n", v};
        parser.parse(3, argv);
        errno = stale ? ERANGE : 0;
        try {
            alloc_begin();
            long long r = arg.as<int64_t>();
            alloc_end("as<int64_t>");
            std::printf("  as<int64_t>(%s%s) = %lld\n", v, stale ? ",stale" : "", r);
        }
        catch (const std::runtime_error& e) {
            std::printf("  as<int64_t>(%s%s) threw %s: %s\n", v, stale ? ",stale" : "", typeid(e).name(),
                        e.what());
        }
    };
    for (const char* v : {"42", "-17", "0", "", "abc", "12abc", "99999999999999999999", " 8"})
        as_int(v, false);
    as_int("5", true);
    try {
        throw CliParseException("direct");
    }
    catch (const std::exception& e) {
        auto p = dynamic_cast<const CliParseException*>(&e);
        std::printf("  direct: %s %d\n", e.what(), p != nullptr);
    }
}

// util/platform_info.cpp: the probe interposes uname to feed fields of every
// std::string length class (SSO, 16..29, >=30, the full 64) and to force a
// failure; `info` is pre-filled with SSO/heap strings to exercise move-assign.
namespace {
int g_un_mode = 0; // 0 real, 1 short, 2 long, 3 mixed, 4 fail
} // namespace
extern "C" int uname(struct utsname* u)
{
    using F = int (*)(struct utsname*);
    static F next = reinterpret_cast<F>(dlsym(RTLD_NEXT, "uname"));
    if (g_un_mode == 0)
        return next(u);
    if (g_un_mode == 4) {
        errno = EACCES;
        return -1;
    }
    std::memset(u, 'Z', sizeof *u);
    auto put = [](char* f, size_t n, char c) {
        std::memset(f, c, n);
        f[n] = 0;
    };
    if (g_un_mode == 1) {
        put(u->sysname, 3, 's');
        put(u->release, 0, 'r');
        put(u->version, 15, 'v');
        put(u->machine, 6, 'm');
    }
    else if (g_un_mode == 2) {
        put(u->sysname, 16, 's');
        put(u->release, 29, 'r');
        put(u->version, 30, 'v');
        put(u->machine, 64, 'm');
    }
    else {
        put(u->sysname, 64, 's');
        put(u->release, 31, 'r');
        put(u->version, 2, 'v');
        put(u->machine, 20, 'm');
    }
    put(u->nodename, 10, 'n');
    return 0;
}

void platform_info_checks()
{
    using namespace realm::util;
    std::printf("platform_info:\n");
    {
        struct utsname u;
        ::uname(&u);
        PlatformInfo info;
        get_platform_info(info);
        std::printf("  real: os=%s sys=%d rel=%d ver=%d mach=%d\n", info.osname.c_str(), info.sysname == u.sysname,
                    info.release == u.release, info.version == u.version, info.machine == u.machine);
    }
    auto dump = [](const char* tag, const PlatformInfo& i) {
        const std::string* f[] = {&i.osname, &i.sysname, &i.release, &i.version, &i.machine};
        std::printf("  %s:", tag);
        for (auto s : f)
            std::printf(" [%zu/%zu %.3s]", s->size(), s->capacity(), s->c_str());
        std::printf("\n");
    };
    const char* fills[] = {"", "abc", "0123456789abcdefghij", "0123456789abcdefghij0123456789abcdefghijklmn"};
    for (int mode = 1; mode <= 4; ++mode) {
        g_un_mode = mode;
        for (int fill = 0; fill < 4; ++fill) {
            PlatformInfo info;
            info.osname = fills[fill];
            info.sysname = fills[(fill + 1) % 4];
            info.release = fills[(fill + 2) % 4];
            info.version = fills[(fill + 3) % 4];
            info.machine = fills[fill];
            char tag[32];
            std::snprintf(tag, sizeof tag, "mode %d fill %d", mode, fill);
            alloc_begin();
            try {
                get_platform_info(info);
                alloc_end(tag);
            }
            catch (const std::system_error& e) {
                alloc_end(tag);
                std::printf("  threw code=%d cat=%s what=%s\n", e.code().value(), e.code().category().name(),
                            e.what());
            }
            dump(tag, info);
        }
        alloc_begin();
        try {
            std::string s = get_platform_info();
            alloc_end("string");
            std::printf("  string: %zu/%zu %s\n", s.size(), s.capacity(), s.c_str());
        }
        catch (const std::exception& e) {
            alloc_end("string");
            std::printf("  string threw %s: %s\n", typeid(e).name(), e.what());
        }
    }
    g_un_mode = 0;
}

// util/enum.cpp: EnumMapper built from tables with short/long names, duplicate
// values and (case-folded) duplicate names, unsorted values so the red-black
// trees rebalance; the tree shape, node colors and allocations are printed.
namespace {
enum class Colour { red = 3, green = -7, blue = 12 };
struct ColourSpec {
    static constexpr realm::util::EnumAssoc map[] = {
        {3, "Red"}, {-7, "GREEN"}, {12, "blue-ish-long-colour-name"}, {0, nullptr}};
};
template <class K, class V>
void enum_tree_dump(const std::map<K, V>& m, std::string& out)
{
    struct Hdr {
        int color;
        void *parent, *left, *right;
    };
    std::function<void(const std::_Rb_tree_node_base*)> rec = [&](const std::_Rb_tree_node_base* n) {
        if (!n) {
            out += ".";
            return;
        }
        auto v = static_cast<const std::_Rb_tree_node<std::pair<const K, V>>*>(n)->_M_valptr();
        std::ostringstream os;
        os << "(" << (n->_M_color == std::_S_red ? "r" : "b") << ":" << v->first << "=" << v->second;
        out += os.str();
        rec(n->_M_left);
        rec(n->_M_right);
        out += ")";
    };
    // The root is the header's parent; the header is the first node-base in the map.
    auto hdr = reinterpret_cast<const std::_Rb_tree_node_base*>(reinterpret_cast<const char*>(&m) + 8);
    rec(hdr->_M_parent);
    out += " n=" + std::to_string(m.size());
}
} // namespace

void enum_checks()
{
    using namespace realm;
    std::printf("enum:\n");
    std::vector<std::vector<util::EnumAssoc>> tables = {
        {{0, nullptr}},
        {{5, "five"}, {1, "one"}, {9, "nine"}, {3, "three"}, {7, "seven"}, {2, "two"}, {8, "eight"},
         {4, "four"}, {6, "six"}, {0, nullptr}},
        {{1, "Alpha"}, {2, "ALPHA"}, {1, "beta-duplicate-value-long-name"}, {3, "Gamma-Is-A-Longer-Name"},
         {4, "\xc3\x89t\xc3\xa9"}, {5, ""}, {6, "MIXED_case_123"}, {7, "alpha"}, {0, nullptr}},
        {{10, "j"}, {20, "i"}, {30, "h"}, {40, "g"}, {50, "f"}, {60, "e"}, {70, "d"}, {80, "c"}, {90, "b"},
         {100, "a"}, {-1, "zzzzzzzzzzzzzzzz"}, {0, nullptr}},
    };
    for (size_t t = 0; t < tables.size(); ++t) {
        for (bool ic : {false, true}) {
            alloc_begin();
            auto* m = new _impl::EnumMapper(tables[t].data(), ic);
            char tag[32];
            std::snprintf(tag, sizeof tag, "table %zu ic=%d", t, int(ic));
            alloc_end(tag);
            std::string a, b;
            enum_tree_dump(m->value_to_name, a);
            enum_tree_dump(m->name_to_value, b);
            std::printf("  v2n %s\n  n2v %s\n", a.c_str(), b.c_str());
            for (const char* q : {"one", "ONE", "Alpha", "alpha", "ALPHA", "", "\xc3\x89T\xc3\xa9", "\xc3\x89t\xc3\xa9",
                                  "gamma-is-a-longer-name", "Gamma-Is-A-Longer-Name", "mixed_CASE_123", "zzzzzzzzzzzzzzzz",
                                  "zzzzzzzzzzzzzzzzz", "nine", "a"}) {
                for (bool pic : {false, true}) {
                    int v = -999;
                    std::string s = q;
                    alloc_begin();
                    bool ok = m->parse(s, v, pic);
                    char t2[16];
                    std::snprintf(t2, sizeof t2, "parse%d", int(pic));
                    alloc_end(t2);
                    std::printf("  parse(%s,%d) found=%d v=%d\n", q, int(pic), int(ok), v);
                }
            }
            alloc_begin();
            delete m;
            alloc_end("delete");
        }
    }
    using E = util::Enum<Colour, ColourSpec, true>;
    for (Colour c : {Colour::red, Colour::green, Colour::blue, Colour(99)}) {
        std::ostringstream os;
        os << E(c);
        std::printf("  str(%d)=%s\n", int(c), os.str().c_str());
    }
    for (const char* in : {"red", "Green", "BLUE-ISH-LONG-COLOUR-NAME", "purple", "12"}) {
        std::istringstream is(in);
        E e;
        is >> e;
        std::printf("  in(%s) fail=%d val=%d\n", in, int(is.fail()), int(Colour(e)));
    }
}

// util/json_parser.cpp: the error category (RTTI, messages, conditions, the
// unreachable message in a child), and unescape_string on every escape form,
// including the oracle's surrogate-pair quirk and invalid/short \u escapes.
void json_parser_checks()
{
    using namespace realm;
    using util::JSONParser;
    std::printf("json_parser:\n");
    const std::error_category& cat = JSONParser::error_category;
    std::printf("  name=%s same=%d ti=%s cast=%d\n", cat.name(), &cat == &JSONParser::error_category,
                typeid(cat).name(), dynamic_cast<const JSONParser::ErrorCategory*>(&cat) != nullptr);
    for (int e = 1; e <= 2; ++e) {
        alloc_begin();
        std::string m = cat.message(e);
        alloc_end("message");
        std::error_condition c = util::make_error_condition(JSONParser::Error(e));
        std::error_condition d = cat.default_error_condition(e);
        std::printf("  %d: %s (%zu/%zu) cond=%d %s same_cat=%d eq=%d equiv=%d,%d\n", e, m.c_str(), m.size(),
                    m.capacity(), c.value(), c.message().c_str(), &c.category() == &cat, c == d,
                    cat.equivalent(e, c), cat.equivalent(std::error_code(e, cat), e));
    }
    report_terminate_full("message(3)", [&] {
        (void)cat.message(3);
    });
    auto unesc = [](const std::string& body) {
        std::string quoted = "\"" + body + "\"";
        JSONParser::Event ev(JSONParser::EventType::string);
        ev.range = StringData(quoted.data(), quoted.size());
        std::vector<char> buf(body.size() + 8, '#');
        StringData r = ev.unescape_string(buf.data());
        std::string hex;
        for (size_t k = 0; k < r.size(); ++k) {
            char h[4];
            std::snprintf(h, sizeof h, "%02x", unsigned(static_cast<unsigned char>(r.data()[k])));
            hex += h;
        }
        std::printf("  unescape [%s] -> %zu same_buf=%d %s next=%c\n", body.c_str(), r.size(),
                    r.data() == buf.data(), hex.c_str(), buf[r.size()]);
    };
    for (const char* b :
         {"", "plain", "a\\\"b\\\\c\\/d\\be\\ff\\ng\\rh\\ti", "\\x\\q\\0", "\\u0041", "\\u00e9", "\\u07FF",
          "\\u0800", "\\u20AC", "\\uFFFF", "\\uD83D\\uDE00", "\\uDBFF\\uDFFFz", "\\uD83D", "\\uD83Dx",
          "\\uD83D\\u0041", "\\uD83D\\uZZZZ", "\\uD83D\\uD83D", "\\uD83D\\uDE0", "\\uDC00", "\\uZZZZ", "\\u12",
          "\\u123", "\\u1234", "ab\\u123", "\\u00G1", "tail\\", "\\\\\\", "\xc3\xa9\\u00\xff\xff",
          "\\u\xff\xff\xff\xff", "\\u0000", "\\u007f\\u0080", "x\\uD800\\uDC00y"})
        unesc(b);
    // The byte after the escaped body (normally the closing quote) is a hex
    // digit here, so an off-by-one length test on \u would read it.
    for (const char* raw : {"\"\\u123A", "\"x\\uD83D\\uDE0F"}) {
        JSONParser::Event ev(JSONParser::EventType::string);
        ev.range = StringData(raw);
        char buf[32];
        StringData r = ev.unescape_string(buf);
        std::printf("  raw [%s] -> %zu:", raw, r.size());
        for (size_t k = 0; k < r.size(); ++k)
            std::printf("%02x", unsigned(static_cast<unsigned char>(r.data()[k])));
        std::printf("\n");
    }
    std::string doc = "{\"k\\u00e9y\": [\"v\\n1\", \"\\uD834\\uDD1E\", 12, true, null]}";
    JSONParser parser(doc);
    auto ec = parser.parse([&](const JSONParser::Event& ev) noexcept -> std::error_condition {
        if (ev.type == JSONParser::EventType::string) {
            char buf[64];
            StringData r = ev.unescape_string(buf);
            std::printf("  event string %zu\n", r.size());
        }
        return {};
    });
    std::printf("  parse ec=%d\n", ec.value());
    JSONParser bad("[1, ");
    auto ec2 = bad.parse([](const JSONParser::Event&) noexcept -> std::error_condition {
        return {};
    });
    std::printf("  bad ec=%d %s %s\n", ec2.value(), ec2.category().name(), ec2.message().c_str());
}

// util/bson/regular_expression.cpp: both constructors (option strings with
// every flag, repeats, an invalid char after a long pattern so the unwind
// frees it), pattern() copies, options(), and operator<< with and without a
// field width.
void bson_regex_checks()
{
    using realm::bson::RegularExpression;
    std::printf("bson_regex:\n");
    for (const char* pat : {"", "a.c", "^[a-z]+(foo|bar)*\\d{2,}$ long pattern"}) {
        for (const char* opts : {"", "i", "imsx", "xsmi", "iiii", "mx", "iq", "Q", "m\xff"}) {
            alloc_begin();
            try {
                RegularExpression re(pat, std::string(opts));
                std::string p = re.pattern();
                std::ostringstream os;
                os << re.options();
                alloc_end("ctor");
                std::printf("  [%s]/[%s] -> opts=%d pattern=%zu/%zu out=%s\n", pat, opts, int(re.options()), p.size(),
                            p.capacity(), os.str().c_str());
            }
            catch (const std::runtime_error& e) {
                alloc_end("ctor");
                std::printf("  [%s]/[%s] threw %s: %s\n", pat, opts, typeid(e).name(), e.what());
            }
        }
    }
    for (int o : {0, 1, 6, 15, 16, -1}) {
        alloc_begin();
        RegularExpression re(std::string("pattern-with-more-than-15"), RegularExpression::Option(o));
        alloc_end("ctor(opt)");
        std::ostringstream os;
        os << std::setw(3) << std::setfill('*') << re.options() << "|";
        std::printf("  opt %d -> %d width-out=%s\n", o, int(re.options()), os.str().c_str());
    }
    RegularExpression def;
    std::ostringstream os;
    os << def.options();
    std::printf("  default -> %d [%s] [%s]\n", int(def.options()), def.pattern().c_str(), os.str().c_str());
}

// impl/simulated_failure.cpp (simulated failures compiled out): the
// realm.simulated_failure category through make_error_code, every message
// (with allocation log and capacity), out-of-range values, RTTI, conditions.
void simulated_failure_checks()
{
    using realm::_impl::SimulatedFailure;
    std::printf("simulated_failure:\n");
    std::error_code first = realm::_impl::make_error_code(SimulatedFailure::generic);
    const std::error_category& cat = first.category();
    std::printf("  name=%s ti=%s\n", cat.name(), typeid(cat).name());
    for (int v : {0, 1, 2, 3, 4, 5, 6, 7, 8, -1, 1000}) {
        std::error_code ec = realm::_impl::make_error_code(SimulatedFailure::FailureType(v));
        alloc_begin();
        std::string m = ec.message();
        alloc_end("message");
        std::error_condition c = ec.default_error_condition();
        std::printf("  %d: value=%d same_cat=%d [%s] %zu/%zu cond=%d,%d equiv=%d\n", v, ec.value(),
                    &ec.category() == &cat, m.c_str(), m.size(), m.capacity(), c.value(), &c.category() == &cat,
                    cat.equivalent(v, c));
    }
}

// util/timestamp_formatter.cpp: every precision, formats with and without a
// seconds split (%S, %T, none, trailing %, %%S, long segments on the heap),
// UTC and a POSIX TZ for localtime, a result that overflows the 64-byte
// buffer (throws), the chrono overload, and allocation logs of the ctor.
void timestamp_formatter_checks()
{
    using realm::util::TimestampFormatter;
    std::printf("timestamp_formatter:\n");
    setenv("TZ", "EST5EDT,M3.2.0,M11.1.0", 1);
    tzset();
    const char* formats[] = {"%FT%T%z", "%Y-%m-%d %H:%M:%S", "%Y", "%H:%M:%S!", "date %d/%m/%Y time %H:%M:%S zone %Z",
                             "%", "%%S %%T x", "%S", "[%T]", "%A %B %d %Y %H:%M:%S %p %j %U %W %c %x %X %Z", "%c %c %c %S tail"};
    for (const char* f : formats) {
        for (int p = 0; p < 4; ++p) {
            for (bool utc : {true, false}) {
                TimestampFormatter::Config config;
                config.utc_time = utc;
                config.precision = TimestampFormatter::Precision(p);
                config.format = f;
                alloc_begin();
                auto* tf = new TimestampFormatter(config);
                alloc_end("ctor");
                for (std::pair<std::time_t, long> t :
                     {std::pair<std::time_t, long>{0, 0}, {1700000000, 123456789}, {-86401, 999999999}, {951782400, 5}}) {
                    try {
                        alloc_begin();
                        auto sv = tf->format(t.first, t.second);
                        alloc_end("format");
                        std::printf("  [%s] p=%d utc=%d t=%lld -> %zu [%.*s]\n", f, p, int(utc), (long long)t.first,
                                    sv.size(), int(sv.size()), sv.data());
                    }
                    catch (const std::exception& e) {
                        alloc_end("format");
                        std::printf("  [%s] p=%d utc=%d t=%lld threw %s: %s\n", f, p, int(utc), (long long)t.first,
                                    typeid(e).name(), e.what());
                    }
                }
                alloc_begin();
                delete tf;
                alloc_end("delete");
            }
        }
    }
    TimestampFormatter def;
    auto tp = std::chrono::system_clock::time_point(std::chrono::seconds(1234567890)) + std::chrono::microseconds(42);
    auto sv = def.format(tp);
    std::printf("  default chrono -> [%.*s]\n", int(sv.size()), sv.data());
    TimestampFormatter::Config c2;
    c2.utc_time = true;
    c2.precision = TimestampFormatter::Precision::microseconds;
    TimestampFormatter tf2(c2);
    sv = tf2.format(tp);
    std::printf("  utc micro chrono -> [%.*s]\n", int(sv.size()), sv.data());
    unsetenv("TZ");
    tzset();
}

// util/uri.cpp: the constructor on inputs whose parts cross the 15/30-byte
// string capacities, try_parse and parse (ok, missing scheme, missing server),
// every setter (accepted and rejected values, short and long, self
// assignment), canonicalize, get_auth on many authorities, and percent
// encode/decode (including every error), each with its allocation log and
// the strings' capacities.
static void uri_print(const char* tag, const realm::util::Uri& u)
{
    std::printf("  %s: [%s|%zu] [%s|%zu] [%s|%zu] [%s|%zu] [%s|%zu] abs=%d recompose=[%s]\n", tag,
                u.get_scheme().c_str(), u.get_scheme().capacity(), u.get_auth().c_str(), u.get_auth().capacity(),
                u.get_path().c_str(), u.get_path().capacity(), u.get_query().c_str(), u.get_query().capacity(),
                u.get_frag().c_str(), u.get_frag().capacity(), int(u.is_absolute()), u.recompose().c_str());
}

static const char* uri_msg(const std::exception& e)
{
    // what() of an ExceptionWithBacktrace appends a backtrace.
    if (auto b = dynamic_cast<const realm::util::detail::ExceptionWithBacktraceBase*>(&e))
        return b->message();
    return e.what();
}

void uri_checks()
{
    using realm::util::Uri;
    std::printf("uri:\n");
    const char* inputs[] = {
        "",
        ":",
        "http:",
        "http://",
        "http://host",
        "http://host:8080/path?q=1#frag",
        "https://user:pw@example.com:443/a/b/c?x=y&z=w#section-1",
        "wss://a-very-long-host-name.example.org/some/long/path/segment?query-string=1234567890#fragment-tail",
        "mongodb+srv://cluster0.abcde.mongodb.net/?retryWrites=true",
        "//authority-only/path",
        "//host",
        "//h?q#f",
        "//",
        "/just/a/path",
        "relative/path?only=query",
        "?q",
        "#f",
        "a:b:c",
        "x/y:z",
        "abcdefghijklmnopqrstuvwxyz0123:rest",
        "abcdefghijklmnop:rest",
        "s://abcdefghijklmnopq",
        "s://abcdefghijklmnopqrstuvwxyz0/p",
        "s://h/abcdefghijklmnopqrstuvwxyz0123456789",
        "s://h?abcdefghijklmn",
        "s://h#abcdefghijklmnopqrstuvwx",
        "http://[::1]:9090/ipv6",
        "file:///etc/hosts",
        "mailto:someone@example.com",
        "realm://@:/",
        "http://user@host",
        "http://u@h@x:1:2/",
    };
    for (const char* in : inputs) {
        std::printf(" input [%s]\n", in);
        alloc_begin();
        auto* u = new Uri(std::string_view(in));
        alloc_end("ctor");
        uri_print("ctor", *u);
        alloc_begin();
        auto sw = Uri::try_parse(in);
        alloc_end("try_parse");
        if (sw.is_ok())
            uri_print("try_parse ok", sw.get_value());
        else
            std::printf("  try_parse err %d [%s]\n", int(sw.get_status().code()), sw.get_status().reason().c_str());
        try {
            alloc_begin();
            Uri p = Uri::parse(in);
            alloc_end("parse");
            uri_print("parse", p);
        }
        catch (const realm::Exception& e) {
            alloc_end("parse");
            std::printf("  parse threw %s code=%d: %s\n", typeid(e).name(), int(e.code()), e.what());
        }
        Uri c = *u;
        alloc_begin();
        c.canonicalize();
        alloc_end("canonicalize");
        uri_print("canonical", c);
        std::string ui = "old-userinfo-longer-than-15", host = "h", port = "old-port-also-long-enough";
        alloc_begin();
        bool ok = u->get_auth(ui, host, port);
        alloc_end("get_auth");
        std::printf("  get_auth %d [%s|%zu] [%s|%zu] [%s|%zu]\n", int(ok), ui.c_str(), ui.capacity(), host.c_str(),
                    host.capacity(), port.c_str(), port.capacity());
        alloc_begin();
        delete u;
        alloc_end("delete");
    }

    auto setter = [](const char* name, void (Uri::*f)(const std::string&), std::vector<std::string> vals) {
        Uri u("x://h/p?q#f");
        for (auto& v : vals) {
            try {
                alloc_begin();
                (u.*f)(v);
                alloc_end(name);
                uri_print(name, u);
            }
            catch (const std::exception& e) {
                alloc_end(name);
                std::printf("  %s [%s] threw %s: %s\n", name, v.c_str(), typeid(e).name(), uri_msg(e));
            }
        }
        // self assignment through the getter
        const std::string* self = nullptr;
        if (f == &Uri::set_scheme) self = &u.get_scheme();
        if (f == &Uri::set_auth) self = &u.get_auth();
        if (f == &Uri::set_path) self = &u.get_path();
        if (f == &Uri::set_query) self = &u.get_query();
        if (f == &Uri::set_frag) self = &u.get_frag();
        alloc_begin();
        (u.*f)(*self);
        alloc_end(name);
        uri_print(name, u);
    };
    setter("set_scheme", &Uri::set_scheme,
           {"", "http:", "http", ":", "a:b:", "a/b:", "a?:", "a#:", "averyveryverylongschemename:",
            "averyveryverylongschemename/:", "abcdefghijklmnopqrstuvwxyz0123456789:", "s:"});
    setter("set_auth", &Uri::set_auth,
           {"", "/", "//", "x", "/x", "//host", "//host/", "//h?", "//h#", "///", "//user:pw@a-long-host.example:1234",
            "//abcdefghijklmnopqrstuvwxyz0123456789", "//h"});
    setter("set_path", &Uri::set_path,
           {"", "/", "/a?b", "/a#b", "?", "/a/really/long/path/name/here", "rel", "/abcdefghijklmnopqrstuvwxyz0123456789"});
    setter("set_query", &Uri::set_query,
           {"", "?", "q", "?a=b", "?a#b", "??#", "?abcdefghijklmnopqrstuvwxyz", "?#", "?a?b"});
    setter("set_frag", &Uri::set_frag, {"", "#", "f", "#frag", "##", "#abcdefghijklmnopqrstuvwxyz0123456789", "x#"});

    std::string enc_inputs[] = {"",
                                "abcXYZ019-._~",
                                "hello world",
                                "a/b?c=d&e#f",
                                std::string("\x00\x01\x7f\x80\xff", 5),
                                "percent%sign",
                                "unicode \xc3\xa9\xe2\x82\xac",
                                "a long string with many spaces that will need the heap buffer!!",
                                "~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~"};
    for (auto& in : enc_inputs) {
        alloc_begin();
        std::string e = realm::util::uri_percent_encode(in);
        alloc_end("encode");
        std::printf("  encode %zu -> [%s|%zu]\n", in.size(), e.c_str(), e.capacity());
        alloc_begin();
        std::string d = realm::util::uri_percent_decode(e);
        alloc_end("decode");
        std::printf("  decode round trip %d size=%zu cap=%zu\n", int(d == in), d.size(), d.capacity());
    }
    const char* dec_inputs[] = {"",       "abc",   "%41%42%43", "%4a%4A%6f", "%",        "%4",     "%41%",
                                "%41%4",  "%zz",   "%4g",       "%g4",       "a b",      "a+b",    "%2F%3f",
                                "%00x",   "%ff%FE", "abc%",     "%%41",      "ok%41ok%", "%A",     "~._-",
                                "abcdefghijklmnopqrstuvwxyz%20ABCDEFGHIJKLMNOPQRSTUVWXYZ"};
    for (const char* in : dec_inputs) {
        try {
            alloc_begin();
            std::string d = realm::util::uri_percent_decode(in);
            alloc_end("decode");
            std::printf("  decode [%s] -> %zu cap=%zu [", in, d.size(), d.capacity());
            for (unsigned char ch : d)
                std::printf("%02x", ch);
            std::printf("]\n");
        }
        catch (const std::exception& e) {
            alloc_end("decode");
            std::printf("  decode [%s] threw %s: %s\n", in, typeid(e).name(), uri_msg(e));
        }
    }
}

// util/load_file.cpp: files whose sizes straddle the Buffer growth steps
// (256, then x1.5) and the string's local capacity, a path that cannot be
// opened, and a directory; allocation logs, sizes, capacities and contents.
void load_file_checks()
{
    std::printf("load_file:\n");
    char dir[] = "/tmp/realm_load_file_XXXXXX";
    if (!mkdtemp(dir)) {
        std::printf("  mkdtemp failed\n");
        return;
    }
    size_t sizes[] = {0, 1, 15, 16, 255, 256, 257, 383, 384, 385, 576, 577, 1000, 4096, 70000};
    for (size_t n : sizes) {
        std::string path = std::string(dir) + "/f" + std::to_string(n);
        {
            FILE* f = std::fopen(path.c_str(), "wb");
            for (size_t i = 0; i < n; ++i)
                std::fputc(int((i * 131 + n) & 0xff), f);
            std::fclose(f);
        }
        alloc_begin();
        std::string s = realm::util::load_file(path);
        alloc_end("load_file");
        unsigned h = 2166136261u;
        for (unsigned char c : s)
            h = (h ^ c) * 16777619u;
        std::printf("  size %zu -> %zu cap=%zu hash=%08x\n", n, s.size(), s.capacity(), h);
        std::remove(path.c_str());
    }
    for (std::string bad : {std::string(dir) + "/missing", std::string(dir)}) {
        try {
            alloc_begin();
            std::string s = realm::util::load_file(bad);
            alloc_end("load_file");
            std::printf("  [%s] -> %zu\n", bad.c_str() + std::strlen(dir), s.size());
        }
        catch (const realm::Exception& e) {
            alloc_end("load_file");
            std::string w = e.what();
            for (size_t p; (p = w.find(dir)) != std::string::npos;)
                w.replace(p, std::strlen(dir), "<dir>");
            std::printf("  [%s] threw %s code=%d: %s\n", bad.c_str() + std::strlen(dir), typeid(e).name(),
                        int(e.code()), w.c_str());
        }
    }
    rmdir(dir);
}

// util/timestamp_logger.cpp: the probe interposes clock_gettime so that
// system_clock::now() is fixed (including negative and sub-second times);
// std::cerr is redirected into a string. Loggers with several configs and
// thresholds log at every level through two categories; a format that
// overflows the formatter's buffer throws out of do_log (the mutex must be
// released: logging again works). Allocation logs of ctor/log/delete.
namespace {
bool g_fake_clock = false;
struct timespec g_fake_now;
} // namespace
extern "C" int clock_gettime(clockid_t id, struct timespec* ts)
{
    using F = int (*)(clockid_t, struct timespec*);
    static F next = reinterpret_cast<F>(dlsym(RTLD_NEXT, "clock_gettime"));
    if (g_fake_clock && id == CLOCK_REALTIME) {
        *ts = g_fake_now;
        return 0;
    }
    return next(id, ts);
}

void timestamp_logger_checks()
{
    using namespace realm::util;
    std::printf("timestamp_logger:\n");
    std::ostringstream captured;
    auto* old_buf = std::cerr.rdbuf(captured.rdbuf());
    g_fake_clock = true;
    setenv("TZ", "UTC0", 1);
    tzset();
    struct Cfg {
        bool utc;
        int precision;
        const char* format;
        Logger::Level level;
    } cfgs[] = {
        {true, 0, "%FT%T", Logger::Level::all},
        {false, 1, "%Y-%m-%d %H:%M:%S", Logger::Level::info},
        {true, 2, "[%T]", Logger::Level::warn},
        {true, 3, "%Y", Logger::Level::trace},
        {true, 2, "%c %c %c %S tail", Logger::Level::all},
    };
    struct timespec times[] = {{1700000000, 123456789}, {0, 0}, {-1, 999999999}, {951782400, 5}};
    for (auto& c : cfgs) {
        TimestampStderrLogger::Config config;
        config.utc_time = c.utc;
        config.precision = TimestampStderrLogger::Precision(c.precision);
        config.format = c.format;
        alloc_begin();
        auto* lg = new TimestampStderrLogger(config, c.level);
        alloc_end("ctor");
        std::printf("  [%s] type=%s threshold=%d\n", c.format, typeid(*lg).name(), int(lg->get_level_threshold()));
        for (auto& t : times) {
            g_fake_now = t;
            for (auto lvl : {Logger::Level::trace, Logger::Level::info, Logger::Level::warn, Logger::Level::error,
                             Logger::Level::fatal}) {
                try {
                    alloc_begin();
                    lg->log(lvl, "message %1 at %2", int(lvl), (long long)t.tv_sec);
                    lg->log(LogCategory::storage, lvl, "storage %1", "a fairly long message text, past SSO");
                    alloc_end("log");
                }
                catch (const std::exception& e) {
                    alloc_end("log");
                    std::printf("  log threw %s: %s\n", typeid(e).name(), e.what());
                }
            }
        }
        std::string out = captured.str();
        captured.str("");
        std::printf("  output:\n%s", out.c_str());
        alloc_begin();
        delete lg;
        alloc_end("delete");
    }
    {
        TimestampStderrLogger def;
        g_fake_now = {1234567890, 42000};
        def.log(Logger::Level::fatal, "default config");
        std::printf("  default -> %s", captured.str().c_str());
        captured.str("");
    }
    g_fake_clock = false;
    unsetenv("TZ");
    tzset();
    std::cerr.rdbuf(old_buf);
}

// chunked_binary.cpp: ChunkedBinaryData over a plain BinaryData (null,
// empty, short, long) and over BinaryColumn rows (null, empty, small, a
// 300-byte blob, and a 17 MiB blob read in several chunks): size, is_null,
// empty, operator[] (every chunk boundary and out of range: throws),
// hex_dump (separators incl. empty and null, min_digits), write_to, copy_to
// into AppendBuffers of different starting sizes, get_first_chunk,
// iterator(); allocation logs.
void chunked_binary_checks()
{
    using namespace realm;
    std::printf("chunked_binary:\n");
    std::vector<std::string> keep;
    auto blob = [&](size_t n, char seed) {
        keep.emplace_back(n, seed);
        for (size_t i = 0; i < n; ++i)
            keep.back()[i] = char(seed + i * 13);
        return BinaryData(keep.back().data(), n);
    };
    BinaryColumn col(Allocator::get_default());
    col.create();
    col.add(BinaryData());
    col.add(blob(0, 'e'));
    col.add(blob(5, 'a'));
    col.add(blob(300, 'q'));
    col.add(blob(17 * 1024 * 1024 + 5, 'B'));
    auto hash = [](const char* p, size_t n) {
        uint64_t h = 1469598103934665603ull;
        for (size_t i = 0; i < n; ++i)
            h = (h ^ uint8_t(p[i])) * 1099511628211ull;
        return (unsigned long long)h;
    };
    auto show = [&](const char* label, const ChunkedBinaryData& c, bool small) {
        size_t sz = c.size();
        std::printf("  %s: size %zu null %d empty %d\n", label, sz, int(c.is_null()), int(c.empty()));
        size_t idxs[] = {0, 1, 4, 5, 299, 300, 16 * 1024 * 1024 - 1, 16 * 1024 * 1024, sz - 1, sz, sz + 7};
        for (size_t i : idxs) {
            try {
                std::printf("   [%zu] = %d\n", i, int(c[i]));
            }
            catch (const Exception& e) {
                std::printf("   [%zu] threw %s code=%d: %s\n", i, typeid(e).name(), int(e.code()), e.what());
            }
        }
        if (small) {
            for (const char* sep : {" ", "", ", ", (const char*)nullptr}) {
                for (int md : {-1, 0, 1, 2, 5}) {
                    alloc_begin();
                    std::string d = c.hex_dump(sep, md);
                    alloc_end("hex_dump");
                    std::printf("   hex(%s,%d) %zu cap %zu: %.80s\n", sep ? sep : "null", md, d.size(), d.capacity(),
                                d.c_str());
                }
            }
        }
        else {
            alloc_begin();
            std::string d = c.hex_dump();
            alloc_end("hex_dump");
            std::printf("   hex size %zu cap %zu hash %016llx\n", d.size(), d.capacity(), hash(d.data(), d.size()));
        }
        {
            util::ResettableExpandableBufferOutputStream out;
            out << "pre:";
            c.write_to(out);
            std::printf("   write_to size %zu hash %016llx\n", out.size(), hash(out.data(), out.size()));
        }
        for (size_t start : {size_t(0), size_t(3), size_t(200), size_t(400)}) {
            util::AppendBuffer<char> buf;
            buf.resize(start);
            for (size_t i = 0; i < start; ++i)
                buf.data()[i] = char('x' + i);
            alloc_begin();
            c.copy_to(buf);
            alloc_end("copy_to");
            std::printf("   copy_to from %zu: size %zu cap %zu hash %016llx\n", start, buf.size(), buf.capacity(),
                        hash(buf.data(), buf.size()));
        }
        BinaryIterator it = c.iterator();
        BinaryData first = it.get_next();
        std::printf("   iterator first chunk %zu null %d\n", first.size(), int(first.is_null()));
    };
    show("default", ChunkedBinaryData(), true);
    show("bd null", ChunkedBinaryData(BinaryData()), true);
    show("bd empty", ChunkedBinaryData(blob(0, 'z')), true);
    show("bd short", ChunkedBinaryData(blob(7, 'k')), true);
    show("bd long", ChunkedBinaryData(blob(1000, 'L')), false);
    {
        ChunkedBinaryData c(blob(9, 'f'));
        BinaryData f = c.get_first_chunk();
        std::printf("  get_first_chunk %zu hash %016llx\n", f.size(), hash(f.data(), f.size()));
    }
    const char* labels[] = {"col null", "col empty", "col small", "col 300", "col big"};
    for (size_t r = 0; r < 5; ++r)
        show(labels[r], ChunkedBinaryData(col, r), r < 4);
    col.destroy();
}

// util/compression.cpp: not linked into trace_runner. The probe interposes
// the zlib entry points the unit calls (an executable's definitions win over
// libz's) to count init/end calls and to force the init failures and the
// unknown inflate() result.
namespace {
int g_z_deflate_init_rc = 0;     // non-zero: deflateInit_ returns it
int g_z_deflate_init_times = -1; // how many more times (-1: always)
int g_z_inflate_init_rc = 0;     // non-zero: inflateInit_ returns it
const char* g_z_inflate_init_msg = nullptr;
int g_z_inflate_rc = 0;          // non-zero: inflate returns it
int g_z_deflate_end_rc = 0;      // non-zero: deflateEnd returns it
std::string g_z_log;
template <class F>
F z_next(const char* name)
{
    return reinterpret_cast<F>(dlsym(RTLD_NEXT, name));
}
} // namespace
extern "C" int deflateInit_(z_streamp s, int level, const char* version, int stream_size)
{
    static auto next = z_next<int (*)(z_streamp, int, const char*, int)>("deflateInit_");
    g_z_log += "dI" + std::to_string(level) + (s->zalloc ? "a" : "") + " ";
    if (g_z_deflate_init_rc && g_z_deflate_init_times != 0) {
        if (g_z_deflate_init_times > 0 && --g_z_deflate_init_times == 0) {
            int rc = g_z_deflate_init_rc;
            g_z_deflate_init_rc = 0;
            return rc;
        }
        return g_z_deflate_init_rc;
    }
    return next(s, level, version, stream_size);
}
extern "C" int deflateEnd(z_streamp s)
{
    static auto next = z_next<int (*)(z_streamp)>("deflateEnd");
    g_z_log += "dE ";
    int rc = next(s);
    return g_z_deflate_end_rc ? g_z_deflate_end_rc : rc;
}
extern "C" int inflateInit_(z_streamp s, const char* version, int stream_size)
{
    static auto next = z_next<int (*)(z_streamp, const char*, int)>("inflateInit_");
    g_z_log += "iI ";
    if (g_z_inflate_init_rc) {
        s->msg = const_cast<char*>(g_z_inflate_init_msg);
        return g_z_inflate_init_rc;
    }
    return next(s, version, stream_size);
}
extern "C" int inflate(z_streamp s, int flush)
{
    static auto next = z_next<int (*)(z_streamp, int)>("inflate");
    if (g_z_inflate_rc)
        return g_z_inflate_rc;
    return next(s, flush);
}
extern "C" int inflateEnd(z_streamp s)
{
    static auto next = z_next<int (*)(z_streamp)>("inflateEnd");
    g_z_log += "iE ";
    return next(s);
}

namespace {
uint64_t comp_fnv(const char* p, size_t n)
{
    uint64_t h = 1469598103934665603ull;
    for (size_t i = 0; i < n; ++i) {
        h ^= uint8_t(p[i]);
        h *= 1099511628211ull;
    }
    return h;
}
std::string comp_data(int kind, size_t n)
{
    std::string s(n, '\0');
    uint32_t x = 12345u + uint32_t(n);
    for (size_t i = 0; i < n; ++i) {
        switch (kind) {
            case 0: s[i] = 0; break;
            case 1: s[i] = "realm compresses text "[i % 22]; break;
            default:
                x = x * 1103515245u + 12345u;
                s[i] = char(x >> 23);
        }
    }
    return s;
}
struct ChunkStream final : realm::util::InputStream {
    const char* p;
    size_t n;
    size_t chunk;
    int calls = 0;
    int throw_at = -1;
    ChunkStream(const std::string& s, size_t c)
        : p(s.data())
        , n(s.size())
        , chunk(c)
    {
    }
    realm::util::Span<const char> next_block() override
    {
        ++calls;
        if (calls == throw_at)
            throw std::runtime_error("chunk stream throw");
        size_t k = std::min(chunk, n);
        realm::util::Span<const char> r(p, k);
        p += k;
        n -= k;
        return r;
    }
};
void comp_ec(const char* what, std::error_code ec)
{
    std::printf("  %s: %d %s \"%s\"\n", what, ec.value(), ec.category().name(), ec.message().c_str());
}
std::string comp_zlib(const std::string& in, int level = 1)
{
    std::string out(realm::util::compression::compress_bound(in.size()), '\0');
    size_t sz = 0;
    auto ec = realm::util::compression::compress(in, out, sz, level);
    if (ec)
        return std::string();
    out.resize(sz);
    return out;
}
} // namespace

void compression_checks()
{
    using namespace realm::util;
    namespace c = realm::util::compression;
    std::printf("compression:\n");
    const std::error_category& cat = c::error_category();
    std::printf("  category %s typeid %s same %d\n", cat.name(), typeid(cat).name(),
                int(&cat == &c::make_error_code(c::error::corrupt_input).category()));
    for (int v = 1; v <= 8; ++v) {
        alloc_begin();
        std::string m = cat.message(v);
        alloc_end("message");
        std::printf("  message %d: \"%s\" cap %zu\n", v, m.c_str(), m.capacity());
        std::error_code ec = c::make_error_code(c::error(v));
        std::error_condition cond = ec.default_error_condition();
        std::printf("    cond %d %s eq %d %d\n", cond.value(), cond.category().name(), int(ec == cond),
                    int(cat.equivalent(v, cond)));
    }
    report_terminate("message(0)", [&] { (void)cat.message(0); });
    report_terminate("message(9)", [&] { (void)cat.message(9); });
    report_terminate("message(-1)", [&] { (void)cat.message(-1); });

    for (size_t n : {size_t(0), size_t(1), size_t(16382), size_t(16383), size_t(100000), size_t(-1), size_t(-40),
                     size_t(-60), size_t(1) << 63})
        std::printf("  compress_bound(%zu) = %zu\n", n, c::compress_bound(n));

    // compress(): levels, buffer sizes, custom allocator.
    for (int kind = 0; kind < 3; ++kind) {
        for (size_t n : {size_t(0), size_t(1), size_t(100), size_t(5000), size_t(70000)}) {
            std::string in = comp_data(kind, n);
            for (int level : {1, 6, 9, -1, 10}) {
                std::string out(c::compress_bound(n), '\x55');
                size_t sz = 12345;
                g_z_log.clear();
                auto ec = c::compress(in, out, sz, level);
                std::printf("  compress kind %d n %zu level %d: ec %d sz %zu fnv %016llx log %s\n", kind, n, level,
                            ec.value(), sz, (unsigned long long)comp_fnv(out.data(), out.size()), g_z_log.c_str());
            }
            for (size_t cap : {size_t(0), size_t(1), size_t(8), n / 2, n + 5}) {
                std::string out(cap, '\x55');
                size_t sz = 777;
                g_z_log.clear();
                auto ec = c::compress(in, out, sz, 1);
                std::printf("  compress kind %d n %zu cap %zu: ec %d %s sz %zu log %s\n", kind, n, cap, ec.value(),
                            ec.category().name(), sz, g_z_log.c_str());
            }
            for (size_t arena_size : {size_t(0), size_t(1000), size_t(100000), size_t(300000)}) {
                c::CompressMemoryArena arena;
                if (arena_size)
                    arena.resize(arena_size);
                std::string out(c::compress_bound(n), '\0');
                size_t sz = 0;
                auto ec = c::compress(in, out, sz, 1, arena_size ? &arena : nullptr);
                std::printf("  compress arena %zu kind %d n %zu: ec %d sz %zu\n", arena_size, kind, n, ec.value(),
                            sz);
            }
        }
    }
    g_z_deflate_init_rc = Z_MEM_ERROR;
    {
        std::string out(100, '\0');
        size_t sz = 5;
        comp_ec("deflateInit mem error", c::compress("abc", out, sz, 1));
    }
    g_z_deflate_init_rc = Z_STREAM_ERROR;
    {
        std::string out(100, '\0');
        size_t sz = 5;
        comp_ec("deflateInit stream error", c::compress("abc", out, sz, 1));
    }
    g_z_deflate_init_rc = 0;
    g_z_deflate_end_rc = Z_DATA_ERROR;
    {
        std::string out(100, '\0');
        size_t sz = 5;
        comp_ec("deflateEnd error", c::compress("abcabc", out, sz, 1));
        std::printf("    sz %zu\n", sz);
    }
    g_z_deflate_end_rc = 0;

    // CompressMemoryArena itself.
    {
        alloc_begin();
        c::CompressMemoryArena arena;
        arena.resize(100);
        c::Alloc& a = arena;
        // Through the vtable slot: GCC would otherwise devirtualise and
        // inline the header's alloc() into the probe.
        void* (c::Alloc::* volatile alloc_fn)(size_t) noexcept = &c::Alloc::alloc;
        void (c::Alloc::* volatile free_fn)(void*) noexcept = &c::Alloc::free;
        char* base = static_cast<char*>((a.*alloc_fn)(0));
        std::printf("  arena alloc(0) at %td\n", static_cast<char*>(base) - base);
        for (size_t k : {size_t(1), size_t(15), size_t(16), size_t(3), size_t(40), size_t(30), size_t(1), size_t(9)}) {
            void* p = (a.*alloc_fn)(k);
            std::printf("  arena alloc(%zu): %td\n", k, p ? static_cast<char*>(p) - base : ptrdiff_t(-1));
        }
        (a.*free_fn)(base);
        std::printf("  typeid %s\n", typeid(a).name());
        alloc_end("arena");
        c::Alloc* heap = new c::CompressMemoryArena;
        alloc_begin();
        delete heap;
        alloc_end("arena delete");
    }

    // decompress(Span, Span) and decompress(InputStream&, Span).
    for (int kind = 0; kind < 3; ++kind) {
        for (size_t n : {size_t(1), size_t(300), size_t(70000)}) {
            std::string in = comp_data(kind, n);
            std::string z = comp_zlib(in);
            for (long delta : {0L, -1L, 1L}) {
                std::string out(size_t(long(n) + delta), '\0');
                g_z_log.clear();
                auto ec = c::decompress(z, out);
                std::printf("  decompress kind %d n %zu delta %ld: ec %d match %d log %s\n", kind, n, delta,
                            ec.value(), int(out.compare(0, std::min(out.size(), n), in, 0, std::min(out.size(), n)) == 0),
                            g_z_log.c_str());
            }
            for (size_t chunk : {size_t(1), size_t(7), size_t(1000)}) {
                ChunkStream cs(z, chunk);
                std::string out(n, '\0');
                auto ec = c::decompress(cs, out);
                std::printf("  decompress stream chunk %zu kind %d n %zu: ec %d match %d calls %d\n", chunk, kind, n,
                            ec.value(), int(out == in), cs.calls);
            }
        }
    }
    {
        std::string in = comp_data(1, 1000);
        std::string z = comp_zlib(in);
        std::string out(1000, '\0');
        comp_ec("decompress empty out", c::decompress(z, Span<char>(out.data(), size_t(0))));
        comp_ec("decompress empty in", c::decompress(Span<const char>(z.data(), size_t(0)), out));
        comp_ec("decompress truncated", c::decompress(Span<const char>(z.data(), z.size() - 3), out));
        comp_ec("decompress truncated body", c::decompress(Span<const char>(z.data(), z.size() / 2), out));
        std::string trailing = z + "xy";
        comp_ec("decompress trailing", c::decompress(trailing, out));
        std::string bad = z;
        bad[5] ^= 0x40;
        comp_ec("decompress corrupt", c::decompress(bad, out));
        std::string bad_sum = z;
        bad_sum[bad_sum.size() - 1] ^= 1;
        comp_ec("decompress bad checksum", c::decompress(bad_sum, out));
        std::string garbage = "not zlib at all";
        comp_ec("decompress garbage", c::decompress(garbage, out));
        std::string dict("\x78\xbb\x00\x00\x00\x01", 6);
        comp_ec("decompress dictionary", c::decompress(dict, out));
        std::string small(10, '\0');
        comp_ec("decompress small out", c::decompress(z, small));
        ChunkStream tail(trailing, 7);
        comp_ec("decompress stream trailing", c::decompress(tail, out));
        ChunkStream trunc(z.substr(0, z.size() - 2), 5);
        comp_ec("decompress stream truncated", c::decompress(trunc, out));
        std::string big(5000, '\0');
        ChunkStream shortout(z, 5);
        comp_ec("decompress stream big out", c::decompress(shortout, big));
        ChunkStream empty(std::string(), 5);
        comp_ec("decompress stream empty", c::decompress(empty, out));
        // A throwing source: inflateEnd still runs.
        ChunkStream thrower(z, 10);
        thrower.throw_at = 3;
        g_z_log.clear();
        try {
            (void)c::decompress(thrower, out);
            std::printf("  thrower: no throw\n");
        }
        catch (const std::runtime_error& e) {
            std::printf("  thrower: %s log %s\n", e.what(), g_z_log.c_str());
        }
        g_z_inflate_init_rc = Z_MEM_ERROR;
        g_z_log.clear();
        comp_ec("inflateInit fails", c::decompress(z, out));
        std::printf("    log %s\n", g_z_log.c_str());
        g_z_inflate_init_rc = 0;
        for (int rc : {Z_STREAM_ERROR, Z_MEM_ERROR, Z_ERRNO, Z_VERSION_ERROR}) {
            std::string name = "inflate rc " + std::to_string(rc);
            report_terminate(name.c_str(), [&] {
                g_z_inflate_rc = rc;
                (void)c::decompress(z, out);
            });
        }
    }

    // allocate_and_compress.
    for (int kind = 0; kind < 3; ++kind) {
        for (size_t n : {size_t(0), size_t(10), size_t(300), size_t(2000), size_t(70000)}) {
            std::string in = comp_data(kind, n);
            for (size_t arena_size : {size_t(0), size_t(4096)}) {
                for (size_t vinit : {size_t(0), size_t(200), size_t(300), size_t(100000)}) {
                    c::CompressMemoryArena arena;
                    if (arena_size)
                        arena.resize(arena_size);
                    std::vector<char> v(vinit, 'q');
                    if (vinit == 300)
                        v.reserve(1000);
                    alloc_begin();
                    auto ec = c::allocate_and_compress(arena, in, v);
                    alloc_end("allocate_and_compress");
                    std::printf("  a&c kind %d n %zu arena %zu v %zu: ec %d size %zu cap %zu arena %zu fnv %016llx\n",
                                kind, n, arena_size, vinit, ec.value(), v.size(), v.capacity(), arena.size(),
                                (unsigned long long)comp_fnv(v.data(), v.size()));
                    std::string back(n, '\0');
                    if (!ec && n)
                        std::printf("    roundtrip %d\n", int(!c::decompress(Span<const char>(v.data(), v.size()), back) && back == in));
                }
            }
        }
    }
    g_z_deflate_init_rc = Z_STREAM_ERROR;
    {
        c::CompressMemoryArena arena;
        std::vector<char> v;
        comp_ec("a&c stream error", c::allocate_and_compress(arena, "abc", v));
        std::printf("    v %zu arena %zu\n", v.size(), arena.size());
    }
    g_z_deflate_init_rc = 0;

    // allocate_and_compress_nonportable + the readers.
    for (int kind = 0; kind < 3; ++kind) {
        for (size_t n : {size_t(0), size_t(1), size_t(255), size_t(256), size_t(257), size_t(1000), size_t(70000),
                         size_t(300000)}) {
            std::string in = comp_data(kind, n);
            for (size_t arena_size : {size_t(0), size_t(2048)}) {
                c::CompressMemoryArena arena;
                if (arena_size)
                    arena.resize(arena_size);
                AppendBuffer<char> out;
                if (arena_size)
                    out.resize(3);
                alloc_begin();
                c::allocate_and_compress_nonportable(arena, in, out);
                alloc_end("nonportable");
                std::printf("  np kind %d n %zu arena %zu: size %zu cap %zu arena %zu head %02x fnv %016llx\n", kind,
                            n, arena_size, out.size(), out.capacity(), arena.size(),
                            out.size() ? uint8_t(out.data()[0]) : 0,
                            (unsigned long long)comp_fnv(out.data(), out.size()));
                std::string packed(out.data(), out.size());
                {
                    ChunkStream cs(packed, 3);
                    std::printf("    header size %zu calls %d\n", c::get_uncompressed_size_from_header(cs), cs.calls);
                }
                for (size_t chunk : {size_t(1), size_t(3), size_t(100000)}) {
                    ChunkStream cs(packed, chunk);
                    AppendBuffer<char> back;
                    alloc_begin();
                    auto ec = c::decompress_nonportable(cs, back);
                    alloc_end("decompress_nonportable");
                    std::printf("    dnp chunk %zu: ec %d size %zu cap %zu match %d\n", chunk, ec.value(), back.size(),
                                back.capacity(), int(std::string(back.data(), back.size()) == in));
                }
                for (size_t chunk : {size_t(1), size_t(5), size_t(100000)}) {
                    ChunkStream cs(packed, chunk);
                    size_t total = 99;
                    alloc_begin();
                    auto s = c::decompress_nonportable_input_stream(cs, total);
                    alloc_end("input_stream");
                    if (!s) {
                        std::printf("    dnis chunk %zu: null total %zu\n", chunk, total);
                        continue;
                    }
                    std::string back;
                    int blocks = 0;
                    alloc_begin();
                    for (;;) {
                        auto b = s->next_block();
                        if (!b.size())
                            break;
                        ++blocks;
                        back.append(b.data(), b.size());
                    }
                    alloc_end("input_stream read");
                    std::printf("    dnis chunk %zu: %s total %zu blocks %d match %d\n", chunk, typeid(*s).name(),
                                total, blocks, int(back == in));
                    alloc_begin();
                    s.reset();
                    alloc_end("input_stream delete");
                }
            }
            if (kind == 1 && (n == 1000 || n == 0)) {
                alloc_begin();
                AppendBuffer<char> r = c::allocate_and_compress_nonportable(in);
                alloc_end("nonportable by value");
                std::printf("  np value n %zu: size %zu cap %zu fnv %016llx\n", n, r.size(), r.capacity(),
                            (unsigned long long)comp_fnv(r.data(), r.size()));
            }
        }
    }
    {
        // Hand-made headers.
        auto dnp = [](const char* what, std::string packed) {
            for (size_t chunk : {size_t(1), size_t(2), size_t(3), size_t(5), size_t(100)}) {
                ChunkStream cs(packed, chunk);
                AppendBuffer<char> back;
                auto ec = c::decompress_nonportable(cs, back);
                std::printf("  dnp %s chunk %zu: ec %d size %zu calls %d fnv %016llx\n", what, chunk, ec.value(),
                            back.size(), cs.calls, (unsigned long long)comp_fnv(back.data(), back.size()));
            }
            ChunkStream cs2(packed, 2);
            size_t total = 77;
            alloc_begin();
            auto s = c::decompress_nonportable_input_stream(cs2, total);
            alloc_end("dnis");
            std::printf("    dnis: %s total %zu\n", s ? typeid(*s).name() : "null", total);
            if (s) {
                std::string back2;
                try {
                    for (int i = 0; i < 100; ++i) {
                        auto b = s->next_block();
                        if (!b.size())
                            break;
                        back2.append(b.data(), b.size());
                    }
                    std::printf("    read %zu bytes fnv %016llx\n", back2.size(),
                                (unsigned long long)comp_fnv(back2.data(), back2.size()));
                }
                catch (const std::system_error& e) {
                    std::printf("    read threw %s\n", e.what());
                }
            }
            ChunkStream cs3(packed, 1);
            std::printf("    header size %zu\n", c::get_uncompressed_size_from_header(cs3));
        };
        dnp("empty", std::string());
        dnp("width 9", std::string("\x09", 1));
        dnp("width 15", std::string("\x1f", 1));
        dnp("lzfse", std::string("\x21\x05", 2) + "abcde");
        dnp("algo 15", std::string("\xf1\x05", 2) + "abcde");
        dnp("none short", std::string("\x01\x05", 2) + "abc");
        dnp("none long", std::string("\x01\x03", 2) + "abcdef");
        dnp("none exact", std::string("\x01\x03", 2) + "abc");
        dnp("none truncated header", std::string("\x02\x03", 2));
        dnp("none size 0", std::string("\x00", 1) + "zz");
        std::string z = comp_zlib(comp_data(1, 600));
        dnp("deflate ok", std::string("\x12\x58\x02", 3) + z.substr(2));
        dnp("deflate wrong size", std::string("\x12\x00\x02", 3) + z.substr(2));
        dnp("deflate corrupt", std::string("\x12\x58\x02", 3) + "\xff\xff\xff\xff garbage");
        dnp("deflate truncated", std::string("\x12\x58\x02", 3) + z.substr(2, 20));
        dnp("deflate 2MB", std::string("\x13\x00\x00\x20", 4) + comp_zlib(std::string(2 << 20, 'a')).substr(2));
    }
    // Failures inside the input-stream constructor / compress.
    {
        std::string packed = std::string("\x12\x58\x02", 3) + comp_zlib(comp_data(1, 600)).substr(2);
        g_z_inflate_init_rc = Z_MEM_ERROR;
        g_z_inflate_init_msg = "insufficient memory";
        for (const char* m : {"insufficient memory", "x", "a message of exactly thirty-one!"}) {
            g_z_inflate_init_msg = m;
            ChunkStream cs(packed, 4);
            size_t total = 0;
            g_z_log.clear();
            alloc_begin();
            try {
                auto s = c::decompress_nonportable_input_stream(cs, total);
                alloc_end("dnis init fail");
                std::printf("  dnis init fail: no throw\n");
            }
            catch (const std::system_error& e) {
                alloc_end("dnis init fail");
                std::printf("  dnis init fail: \"%s\" code %d %s log %s\n", e.what(), e.code().value(),
                            e.code().category().name(), g_z_log.c_str());
            }
        }
        g_z_inflate_init_rc = 0;
        g_z_inflate_init_msg = nullptr;
        ChunkStream thrower(std::string("\x01\x05", 2), 2);
        thrower.throw_at = 2;
        size_t total = 0;
        alloc_begin();
        try {
            auto s = c::decompress_nonportable_input_stream(thrower, total);
            alloc_end("dnis none throw");
            std::printf("  dnis none throw: no throw\n");
        }
        catch (const std::runtime_error& e) {
            alloc_end("dnis none throw");
            std::printf("  dnis none throw: %s total %zu\n", e.what(), total);
        }
        ChunkStream zthrow(packed, 4);
        zthrow.throw_at = 3;
        size_t ztotal = 0;
        auto zs = c::decompress_nonportable_input_stream(zthrow, ztotal);
        try {
            for (;;)
                if (!zs->next_block().size())
                    break;
            std::printf("  dnis zlib throw: no throw\n");
        }
        catch (const std::runtime_error& e) {
            std::printf("  dnis zlib throw: %s\n", e.what());
        }
        alloc_begin();
        zs.reset();
        alloc_end("dnis zlib delete");

        g_z_deflate_init_rc = Z_STREAM_ERROR;
        std::string in = comp_data(1, 1000);
        for (int pass = 0; pass < 2; ++pass) {
            c::CompressMemoryArena arena;
            AppendBuffer<char> out;
            alloc_begin();
            try {
                if (pass == 0)
                    c::allocate_and_compress_nonportable(arena, in, out);
                else
                    out = c::allocate_and_compress_nonportable(in);
                alloc_end("np compress error");
                std::printf("  np compress error: no throw\n");
            }
            catch (const std::system_error& e) {
                alloc_end("np compress error");
                std::printf("  np compress error: \"%s\" code %d %s\n", e.what(), e.code().value(),
                            e.code().category().name());
            }
        }
        g_z_deflate_init_rc = 0;
        // out_of_memory from deflateInit: the arena doubles per retry.
        for (int pass = 0; pass < 3; ++pass) {
            c::CompressMemoryArena arena;
            if (pass == 2)
                arena.resize(1000);
            g_z_deflate_init_rc = Z_MEM_ERROR;
            g_z_deflate_init_times = 3;
            alloc_begin();
            if (pass == 1) {
                std::vector<char> v;
                auto ec = c::allocate_and_compress(arena, in, v);
                alloc_end("a&c oom");
                std::printf("  a&c oom: ec %d v %zu arena %zu\n", ec.value(), v.size(), arena.size());
            }
            else {
                AppendBuffer<char> out;
                c::allocate_and_compress_nonportable(arena, in, out);
                alloc_end("np oom");
                std::printf("  np oom pass %d: size %zu arena %zu\n", pass, out.size(), arena.size());
            }
            g_z_deflate_init_rc = 0;
            g_z_deflate_init_times = -1;
        }
        g_z_deflate_init_rc = 0;
    }
}

void sort_descriptor_checks()
{
    using namespace realm;
    std::printf("sort_descriptor:\n");
    char tmpl[] = "/tmp/unwind_sdXXXXXX";
    std::string dir = mkdtemp(tmpl);
    auto db = DB::create(make_in_realm_history(), dir + "/sd.realm");
    auto tr = db->start_write();
    auto u = tr->add_table("class_U");
    auto un = u->add_column(type_String, "name", true);
    auto ui = u->add_column(type_Int, "rank");
    auto t = tr->add_table("class_T");
    auto ci = t->add_column(type_Int, "i");
    auto cs = t->add_column(type_String, "s", true);
    auto cd = t->add_column(type_Double, "d");
    auto cl = t->add_column(*u, "link");
    auto cli = t->add_column_list(type_Int, "li");
    std::vector<ObjKey> ukeys;
    for (int i = 0; i < 6; ++i) {
        auto o = u->create_object();
        if (i % 4 != 3)
            o.set(un, StringData(i % 2 ? "beta" : "alpha"));
        o.set(ui, int64_t((i * 5) % 6));
        ukeys.push_back(o.get_key());
    }
    const char* strs[] = {"pear", "apple", nullptr, "fig", "apple", "kiwi", "a string longer than sixteen"};
    for (int i = 0; i < 40; ++i) {
        auto o = t->create_object();
        o.set(ci, int64_t((i * 7) % 11 - 5));
        o.set(cs, strs[i % 7] ? StringData(strs[i % 7]) : StringData());
        o.set(cd, double((i * 13) % 9) / 4);
        if (i % 5 != 2)
            o.set(cl, ukeys[(i * 3) % 6]);
    }
    auto run = [&](const char* label, DescriptorOrdering& ord) {
        alloc_begin();
        TableView tv = t->where().find_all(ord);
        alloc_end(label);
        sd_show(label, tv);
        std::printf("    desc=%s\n", ord.get_description(t).c_str());
    };
    {
        DescriptorOrdering ord;
        ord.append_sort(SortDescriptor({{cs}, {ci}}, {true, false}));
        run("sort s asc, i desc", ord);
    }
    {
        DescriptorOrdering ord;
        ord.append_sort(SortDescriptor({{cl, un}, {cd}}, {true, true}));
        run("sort link.name asc, d", ord);
    }
    {
        DescriptorOrdering ord;
        ord.append_sort(SortDescriptor({{cl, un}, {cl, ui}, {ci}}, {false, true, false}));
        run("sort link.name desc, link.rank, i desc", ord);
    }
    {
        DescriptorOrdering ord;
        ord.append_sort(SortDescriptor({{cd}}));
        ord.append_sort(SortDescriptor({{cs}}, {false}), SortDescriptor::MergeMode::append);
        ord.append_sort(SortDescriptor({{ci}}), SortDescriptor::MergeMode::prepend);
        run("merge append/prepend", ord);
        ord.append_sort(SortDescriptor({{cs}}, {true}), SortDescriptor::MergeMode::replace);
        run("merge replace", ord);
    }
    {
        DescriptorOrdering ord;
        ord.append_distinct(DistinctDescriptor({{cs}}));
        run("distinct s", ord);
    }
    {
        DescriptorOrdering ord;
        ord.append_distinct(DistinctDescriptor({{cl, un}, {cd}}));
        run("distinct link.name, d", ord);
    }
    for (size_t lim : {size_t(0), size_t(1), size_t(3), size_t(39), size_t(40), size_t(100)}) {
        DescriptorOrdering ord;
        ord.append_sort(SortDescriptor({{ci}, {cs}}, {true, true}));
        ord.append_limit(LimitDescriptor(lim));
        char label[64];
        std::snprintf(label, sizeof label, "sort+limit %zu", lim);
        run(label, ord);
        std::printf("    min_limit=%zd zero=%d\n", ord.get_min_limit() ? ssize_t(*ord.get_min_limit()) : -1,
                    ord.will_limit_to_zero());
    }
    {
        DescriptorOrdering ord;
        ord.append_limit(LimitDescriptor(7));
        ord.append_distinct(DistinctDescriptor({{cs}}));
        ord.append_limit(LimitDescriptor(2));
        run("limit 7, distinct, limit 2", ord);
        std::printf("    sort=%d distinct=%d limit=%d filter=%d size=%zu\n", ord.will_apply_sort(),
                    ord.will_apply_distinct(), ord.will_apply_limit(), ord.will_apply_filter(), ord.size());
        for (size_t k = 0; k < ord.size(); ++k)
            std::printf("    type[%zu]=%d\n", k, int(ord.get_type(k)));
        auto removed = ord.remove_all_limits();
        std::printf("    removed=%zd size=%zu\n", removed ? ssize_t(*removed) : -1, ord.size());
        sd_try("ordering[9]", [&] { (void)ord[9]; });
        DescriptorOrdering copy(ord);
        copy.append(ord);
        DescriptorOrdering moved;
        moved.append(std::move(copy));
        run("appended copy", moved);
    }
    {
        DescriptorOrdering ord;
        ord.append_filter(FilterDescriptor([&](const Obj& o) { return o.get<Int>(ci) % 2 == 0; }));
        ord.append_sort(SortDescriptor({{cd}, {ci}}, {false, true}));
        alloc_begin();
        TableView tv = t->where().find_all(ord);
        alloc_end("filter+sort");
        sd_show("filter+sort", tv);
        std::printf("    filter=%d\n", ord.will_apply_filter());
        sd_try("filter description", [&] { (void)ord.get_description(t); });
    }
    sd_try("sort on list", [&] {
        DescriptorOrdering ord;
        ord.append_sort(SortDescriptor({{cli}}));
        (void)t->where().find_all(ord);
    });
    sd_try("non-link chain", [&] {
        DescriptorOrdering ord;
        ord.append_sort(SortDescriptor({{ci, un}}));
        (void)t->where().find_all(ord);
    });
    sd_try("invalid chain column", [&] {
        DescriptorOrdering ord;
        ord.append_sort(SortDescriptor({{ui, un}}));
        (void)t->where().find_all(ord);
    });
    tr->rollback();
    tr.reset();
    db->close();
    db.reset();
    std::filesystem::remove_all(dir);
}

void table_view_checks()
{
    using namespace realm;
    std::printf("table_view:\n");
    char tmpl[] = "/tmp/unwind_tvXXXXXX";
    std::string dir = mkdtemp(tmpl);
    auto db = DB::create(make_in_realm_history(), dir + "/tv.realm");
    auto tr = db->start_write();
    auto t = tr->add_table("class_T");
    auto ci = t->add_column(type_Int, "i");
    auto cn = t->add_column(type_Int, "n", true);
    auto cf = t->add_column(type_Float, "f", true);
    auto cd = t->add_column(type_Double, "d", true);
    auto ct = t->add_column(type_Timestamp, "t", true);
    auto cdec = t->add_column(type_Decimal, "dec", true);
    auto cm = t->add_column(type_Mixed, "m", true);
    auto cs = t->add_column(type_String, "s", true);
    auto ti = t->add_column_list(type_Int, "li");
    auto u = tr->add_table("class_U");
    auto cl = u->add_column(*t, "link");
    auto cll = u->add_column_list(*t, "links");
    std::vector<ObjKey> keys;
    for (int i = 0; i < 12; ++i) {
        auto o = t->create_object();
        keys.push_back(o.get_key());
        o.set(ci, int64_t((i * 7) % 5 - 2));
        if (i % 3)
            o.set(cn, int64_t(i * 1000 - 4000));
        if (i % 4)
            o.set(cf, float(i) / 3);
        if (i != 5)
            o.set(cd, i % 2 ? double(i) * 1.5 : -double(i));
        if (i % 2)
            o.set(ct, Timestamp(1000 + (i * 37) % 11, i * 3));
        if (i % 5)
            o.set(cdec, Decimal128(i) / Decimal128(4));
        switch (i % 6) {
            case 0: o.set(cm, Mixed(int64_t(i))); break;
            case 1: o.set(cm, Mixed(double(i) / 8)); break;
            case 2: o.set(cm, Mixed(Decimal128(i * 3))); break;
            case 3: o.set(cm, Mixed("str")); break;
            case 4: o.set(cm, Mixed(float(-i))); break;
            default: break;
        }
        o.set(cs, i % 3 ? StringData("b") : StringData("a"));
        o.get_list<int64_t>(ti).add(i);
    }
    t->get_object(keys[3]).set(cf, null::get_null_float<float>());
    t->get_object(keys[7]).set(cd, std::nan(""));
    t->get_object(keys[8]).set(cdec, Decimal128("nan"));
    auto uo = u->create_object();
    uo.set(cl, keys[2]);
    for (int i : {4, 1, 9, 1})
        uo.get_linklist(cll).add(keys[i]);
    u->create_object().set(cl, keys[2]);

    {
        TableView tv = t->where().find_all();
        tv_aggregates("all", tv, t);
        std::printf("    count_int(i,-1)=%zu count_int(n,4000)=%zu count_float=%zu count_double=%zu\n",
                    tv.count_int(ci, -1), tv.count_int(cn, 4000), tv.count_float(cf, 1.0f),
                    tv.count_double(cd, 4.5));
        std::printf("    count_timestamp=%zu count_decimal=%zu count_mixed=%zu count_mixed(str)=%zu\n",
                    tv.count_timestamp(ct, Timestamp(1000 + 37 % 11, 3)), tv.count_decimal(cdec, Decimal128(2) / 4),
                    tv.count_mixed(cm, Mixed(int64_t(6))), tv.count_mixed(cm, Mixed("str")));
        std::printf("    in_sync=%d table_order=%d deleted=%d desc='%s'\n", tv.is_in_sync(), tv.is_in_table_order(),
                    tv.depends_on_deleted_object(), tv.get_descriptor_ordering_description().c_str());
        std::ostringstream js;
        tv.to_json(js);
        std::printf("    json bytes=%zu head=%.60s\n", js.str().size(), js.str().c_str());
        Obj o = tv.get_object(4);
        std::printf("    get_object(4)=%lld target=%s\n", (long long)o.get_key().value,
                    tv.get_target_table()->get_name().data());

        alloc_begin();
        tv.sort(ci, false);
        alloc_end("sort(col)");
        std::printf("    sort(i desc) %s table_order=%d desc='%s'\n", tv_keys(tv).c_str(), tv.is_in_table_order(),
                    tv.get_descriptor_ordering_description().c_str());
        alloc_begin();
        tv.sort(SortDescriptor({{cs}, {cd}}, {true, false}));
        alloc_end("sort(desc)");
        std::printf("    sort(s, d) %s\n", tv_keys(tv).c_str());
        alloc_begin();
        tv.distinct(cs);
        alloc_end("distinct(col)");
        std::printf("    distinct(s) %s\n", tv_keys(tv).c_str());
        tv.distinct(DistinctDescriptor({{ci}}));
        std::printf("    distinct(i) %s\n", tv_keys(tv).c_str());
        tv.limit(LimitDescriptor(2));
        std::printf("    limit(2) %s desc='%s'\n", tv_keys(tv).c_str(),
                    tv.get_descriptor_ordering_description().c_str());
        auto lst = tv.clone_obj_list();
        std::printf("    clone size=%zu key0=%lld\n", lst->size(), (long long)lst->get_key(0).value);
    }
    {
        TableView tv = t->where().greater(ci, -2).find_all();
        tv.filter(FilterDescriptor([&](const Obj& o) { return o.get<int64_t>(ci) != 0; }));
        std::printf("  filter %s\n", tv_keys(tv).c_str());
        DescriptorOrdering ord;
        ord.append_sort(SortDescriptor({{cd}}, {true}));
        ord.append_limit(LimitDescriptor(5));
        ord.append_distinct(DistinctDescriptor({{ci}}));
        alloc_begin();
        tv.apply_descriptor_ordering(ord);
        alloc_end("apply_descriptor_ordering");
        std::printf("  ordering %s\n", tv_keys(tv).c_str());
        tv.update_query(t->where().less(ci, 1));
        std::printf("  update_query %s\n", tv_keys(tv).c_str());
        tv_aggregates("i<1", tv, t);
    }
    {
        TableView sv = t->get_sorted_view(cd, false);
        std::printf("  sorted_view %s table_order=%d\n", tv_keys(sv).c_str(), sv.is_in_table_order());
        TableView bv = t->get_object(keys[2]).get_backlink_view(u, cl);
        std::printf("  backlinks %s deleted=%d\n", tv_keys(bv).c_str(), bv.depends_on_deleted_object());
        auto ll = uo.get_linklist(cll);
        TableView lv = ll.get_sorted_view(ci);
        std::printf("  linklist sorted %s deleted=%d\n", tv_keys(lv).c_str(), lv.depends_on_deleted_object());
        TableView q = ll.get_target_table()->where(ll).find_all();
        std::printf("  query on linklist %s table_order=%d\n", tv_keys(q).c_str(), q.is_in_table_order());
        // Stale keys: remove objects the views hold.
        TableView all = t->where().find_all();
        t->remove_object(keys[4]);
        t->remove_object(keys[6]);
        std::printf("  stale: in_sync=%d\n", all.is_in_sync());
        tv_aggregates("stale", all, t);
        std::printf("    count_int(i,0)=%zu\n", all.count_int(ci, 0));
        all.sort(ci);
        std::printf("  stale sort %s\n", tv_keys(all).c_str());
        all.sync_if_needed();
        std::printf("  resynced %s in_sync=%d\n", tv_keys(all).c_str(), all.is_in_sync());
        lv.sync_if_needed();
        std::printf("  linklist resynced %s\n", tv_keys(lv).c_str());
        u->remove_object(uo.get_key());
        std::printf("  linklist owner gone: deleted=%d\n", lv.depends_on_deleted_object());
        bv.sync_if_needed();
        std::printf("  backlinks resynced %s\n", tv_keys(bv).c_str());
        TableView c = t->where().less(ci, 0).find_all();
        size_t before = t->size();
        c.clear();
        std::printf("  clear: %zu -> %zu objects, view %zu, in_sync=%d\n", before, t->size(), c.size(),
                    c.is_in_sync());
        TableView empty = t->where().equal(ci, 99).find_all();
        tv_aggregates("empty", empty, t);
        std::printf("    count_int=%zu\n", empty.count_int(ci, 0));
    }
    tr->commit_and_continue_as_read();
    {
        TableView tv = tr->get_table("class_T")->where().greater(ci, 0).find_all();
        tv.sort(ci);
        for (auto policy : {PayloadPolicy::Copy, PayloadPolicy::Stay, PayloadPolicy::Move}) {
            auto tr2 = tr->duplicate();
            auto h = tr2->import_copy_of(tv, policy);
            std::printf("  handover %d: size=%zu in_sync=%d keys=%s src_size=%zu\n", int(policy), h->size(),
                        h->is_in_sync(), tv_keys(*h).c_str(), tv.size());
            h->sync_if_needed();
            std::printf("    synced %s\n", tv_keys(*h).c_str());
        }
    }
    tr->promote_to_write();
    {
        auto t2 = tr->get_table("class_T");
        TableView tv = t2->where().find_all();
        try {
            (void)tv.min(ColKey(ColKey::Idx{40}, col_type_Int, ColumnAttrMask(), 9));
            std::printf("  min(bad col): no throw\n");
        }
        catch (const Exception& e) {
            std::printf("  min(bad col): %s\n", e.what());
        }
        std::printf("  min(list col)=%s\n", tv_opt(tv.min(ti)).c_str());
        std::printf("  sum(timestamp)=%s sum(string)=%s\n", tv_opt(tv.sum(ct)).c_str(), tv_opt(tv.sum(cs)).c_str());
        auto bv = std::make_unique<TableView>(t2->where().find_all());
        tr->remove_table("class_U");
        tr->remove_table("class_T");
        try {
            bv->sync_if_needed();
            std::printf("  removed table: no throw\n");
        }
        catch (const Exception& e) {
            std::printf("  removed table: %s\n", e.what());
        }
        try {
            bv->clear();
            std::printf("  clear on removed table: no throw\n");
        }
        catch (const Exception& e) {
            std::printf("  clear on removed table: %s\n", e.what());
        }
    }
    tr->rollback();
}

// util/file.cpp: every File/MapBase/DirScanner member and free function,
// with allocation logs on the success paths (m_path assignment, get_path,
// resolve, parent_dir, temp names, DirScanner names, prealloc's zero chunk,
// copy's buffer), the error paths with their texts and exception types, and
// the REALM_ASSERT_RELEASE / noexcept terminations. posix_fallocate and
// flock are interposed to force their failure paths.
namespace {
int g_fallocate_rc = 0; // returned instead of calling posix_fallocate (0: call it)
bool g_flock_unlock_fails = false;
std::string g_file_dir;
std::string file_mask(std::string s)
{
    for (size_t p; !g_file_dir.empty() && (p = s.find(g_file_dir)) != std::string::npos;)
        s.replace(p, g_file_dir.size(), "<dir>");
    return s;
}
// The random part of a mkdtemp/mkstemp name.
std::string temp_mask(std::string s)
{
    if (s.size() >= 6)
        s.replace(s.size() - 6, 6, "??????");
    return s;
}
template <class F>
void file_report(const char* what, F&& f)
{
    try {
        f();
        std::printf("  %s: no exception\n", what);
    }
    catch (const realm::FileAccessError& e) {
        std::printf("  %s: %s code=%d errno=%d path=%s what=\"%s\"\n", what, typeid(e).name(), int(e.code()),
                    e.get_errno(), file_mask(std::string(e.get_path())).c_str(), file_mask(e.what()).c_str());
    }
    catch (const realm::Exception& e) {
        std::printf("  %s: %s code=%d what=\"%s\"\n", what, typeid(e).name(), int(e.code()),
                    file_mask(e.what()).c_str());
    }
    catch (const std::system_error& e) {
        std::printf("  %s: %s code=%d what=\"%s\"\n", what, typeid(e).name(), e.code().value(),
                    file_mask(e.what()).c_str());
    }
}
} // namespace
extern "C" int posix_fallocate(int fd, off_t off, off_t len)
{
    using F = int (*)(int, off_t, off_t);
    static F next = reinterpret_cast<F>(dlsym(RTLD_NEXT, "posix_fallocate"));
    if (g_fallocate_rc)
        return g_fallocate_rc;
    return next(fd, off, len);
}
extern "C" int flock(int fd, int op)
{
    using F = int (*)(int, int);
    static F next = reinterpret_cast<F>(dlsym(RTLD_NEXT, "flock"));
    if (g_flock_unlock_fails && op == LOCK_UN) {
        errno = EBADF;
        return -1;
    }
    return next(fd, op);
}

void file_checks()
{
    using namespace realm::util;
    std::printf("file:\n");
    char dirbuf[] = "/tmp/rfc_XXXXXX";
    if (!mkdtemp(dirbuf)) {
        check(false, "file_checks mkdtemp");
        return;
    }
    const std::string dir = dirbuf;
    g_file_dir = dir;
    std::printf("  page_size %zu prealloc_supported %d\n", page_size(), int(File::is_prealloc_supported()));

    // Temp names under several TMPDIRs.
    const char* old_tmp = getenv("TMPDIR");
    std::string tmp_saved = old_tmp ? old_tmp : "";
    std::string tmp_long = dir + "/a_rather_long_tmpdir_name_here";
    mkdir(tmp_long.c_str(), 0755);
    for (const char* t : std::initializer_list<const char*>{"", "/tmp", "/tmp/", "@long", "@long/", nullptr}) {
        std::string tv = !t ? "" : (t[0] == '@' ? tmp_long + (t[5] ? "/" : "") : t);
        if (t)
            setenv("TMPDIR", tv.c_str(), 1);
        else
            unsetenv("TMPDIR");
        std::string label = t ? file_mask(tv) : "(unset)";
        if (t && t[0] == '\0') {
            // mkdtemp("realm_XXXXXX") in the cwd: skip the directory, just the file name rule.
        }
        else {
            alloc_begin();
            std::string d = make_temp_dir();
            alloc_end("make_temp_dir");
            std::printf("  temp dir [%s] -> %s cap=%zu dir=%d\n", label.c_str(), file_mask(temp_mask(d)).c_str(),
                        d.capacity(), int(File::is_dir(d)));
            rmdir(d.c_str());
        }
        for (const char* prefix : {"", "p", "a_longer_prefix_value"}) {
            if (t && t[0] == '\0')
                continue;
            alloc_begin();
            std::string f = make_temp_file(prefix);
            alloc_end("make_temp_file");
            std::printf("  temp file [%s] [%s] -> %s cap=%zu exists=%d\n", label.c_str(), prefix,
                        file_mask(temp_mask(f)).c_str(), f.capacity(), int(File::exists(f)));
            unlink(f.c_str());
        }
    }
    setenv("TMPDIR", (dir + "/nonexistent").c_str(), 1);
    file_report("make_temp_dir missing TMPDIR", [] {
        make_temp_dir();
    });
    file_report("make_temp_file missing TMPDIR", [] {
        make_temp_file("x");
    });
    if (old_tmp)
        setenv("TMPDIR", tmp_saved.c_str(), 1);
    else
        unsetenv("TMPDIR");

    // open: m_path assignment for several lengths, reopen into an existing path.
    {
        File f;
        for (std::string name : {"a", "abcdefghijklmn", "abcdefghijklmnopqrstuvwxyz0123456789", "b"}) {
            std::string p = dir + "/" + name;
            alloc_begin();
            f.open(p, File::mode_Write);
            alloc_end("open");
            alloc_begin();
            std::string gp = f.get_path();
            alloc_end("get_path");
            std::printf("  open %zu: attached=%d path=%s cap=%zu size=%lld\n", p.size(), int(f.is_attached()),
                        file_mask(gp).c_str(), gp.capacity(), (long long)f.get_size());
            f.close();
        }
        alloc_begin();
        { File g(dir + "/abcdefghijklmnopqrstuvwxyz0123456789", File::mode_Read); }
        alloc_end("File(path, mode_Read)");
    }
    // Modes, move, read/write/size/seek/lock.
    {
        std::string p = dir + "/data";
        File f(p, File::mode_Write);
        const char text[] = "hello, file world";
        f.write(0, text, sizeof text);
        f.write(100, text, 5);
        char buf[200] = {};
        size_t n = f.read(0, buf, sizeof buf);
        std::printf("  rw: read %zu size %lld [%s] [%.5s]\n", n, (long long)f.get_size(), buf, buf + 100);
        f.seek(7);
        std::printf("  file pos %lld\n", (long long)f.get_file_pos());
        f.resize(50);
        std::printf("  resized %lld static %lld static(path) %lld\n", (long long)f.get_size(),
                    (long long)File::get_size_static(f.get_descriptor()), (long long)File::get_size_static(p));
        f.sync();
        f.barrier();
        File g(p, File::mode_Update);
        std::printf("  lock: %d", int(f.try_lock()));
        std::printf(" other try_lock %d try_rw_lock_shared %d", int(g.try_lock()), int(g.try_rw_lock_shared()));
        f.unlock();
        std::printf(" after unlock %d", int(g.try_rw_lock_shared()));
        std::printf(" excl %d\n", int(f.try_rw_lock_exclusive()));
        g.rw_unlock();
        std::printf("  excl after rw_unlock %d\n", int(f.try_rw_lock_exclusive()));
        f.rw_unlock();
        f.lock();
        alloc_begin();
        File m(std::move(f));
        alloc_end("move ctor");
        std::printf("  moved: src attached=%d dst attached=%d dst path=[%s]\n", int(f.is_attached()),
                    int(m.is_attached()), file_mask(m.get_path()).c_str());
        File h(dir + "/other", File::mode_Write);
        alloc_begin();
        h = std::move(m);
        alloc_end("move assign");
        std::printf("  assigned: dst path=%s size=%lld same=%d same_other=%d\n", file_mask(h.get_path()).c_str(),
                    (long long)h.get_size(), int(h.is_same_file(g)), int(File::is_same_file_static(
                        h.get_descriptor(), g.get_descriptor(), "x", "y")));
        File app(p, File::mode_Append);
        app.write(0, "zz", 2); // O_APPEND: lands at the end
        std::printf("  append size %lld\n", (long long)app.get_size());
        auto id = File::get_unique_id(p);
        auto id2 = File::get_unique_id(g.get_descriptor(), p);
        std::printf("  unique id engaged=%d equal=%d\n", int(bool(id)), int(id && *id == id2));
        std::printf("  unique id missing=%d\n", int(bool(File::get_unique_id(dir + "/nope"))));
        { File e(dir + "/empty", File::mode_Write); }
        std::printf("  unique id empty=%d\n", int(bool(File::get_unique_id(dir + "/empty"))));
        file_report("get_unique_id(fd) empty", [&] {
            File e(dir + "/empty", File::mode_Read);
            File::get_unique_id(e.get_descriptor(), dir + "/empty");
        });
        file_report("get_unique_id(fd) bad", [&] {
            File::get_unique_id(-1, dir + "/bad");
        });
        file_report("get_unique_id(path) ENOTDIR", [&] {
            File::get_unique_id(p + "/sub");
        });
        file_report("dup_file_desc(-1)", [] {
            File::dup_file_desc(-1);
        });
        int d = File::dup_file_desc(g.get_descriptor());
        std::printf("  dup ok %d\n", int(d >= 0));
        ::close(d);
        file_report("read_static bad fd", [] {
            char b[4];
            File::read_static(-1, 0, b, 4);
        });
        file_report("write_static bad fd", [] {
            File::write_static(-1, 0, "abcd", 4);
        });
        file_report("seek_static negative", [] {
            File::seek_static(0x7fff, 0);
        });
        file_report("get_size_static(fd) bad", [] {
            File::get_size_static(-1);
        });
        file_report("resize negative", [&] {
            g.resize(-1);
        });
        std::printf("  read_static past end %zu\n", File::read_static(g.get_descriptor(), 1 << 20, buf, 10));
    }
    // prealloc: posix_fallocate, its manual fallback (zero chunk) and its errors.
    {
        std::string p = dir + "/prealloc";
        File f(p, File::mode_Write);
        f.prealloc(10);
        f.prealloc(5); // smaller: nothing
        std::printf("  prealloc %lld\n", (long long)f.get_size());
        for (int rc : {EOPNOTSUPP, EINVAL, EPERM}) {
            g_fallocate_rc = rc;
            alloc_begin();
            f.prealloc(f.get_size() + 5000);
            alloc_end("prealloc manual");
            g_fallocate_rc = 0;
            std::printf("  prealloc manual(%d) -> %lld\n", rc, (long long)f.get_size());
        }
        std::printf("  prealloc_if_supported(0 size) %d\n", int(f.prealloc_if_supported(0, 0)));
        for (int rc : {ENOSPC, EDQUOT, EIO}) {
            g_fallocate_rc = rc;
            file_report("prealloc error", [&] {
                f.prealloc(f.get_size() + 10);
            });
            g_fallocate_rc = 0;
        }
    }
    // Errors of open.
    file_report("open missing parent (Write)", [&] {
        File f(dir + "/no/such", File::mode_Write);
    });
    file_report("open missing (Read)", [&] {
        File f(dir + "/no_such", File::mode_Read);
    });
    file_report("open ENOTDIR", [&] {
        File f(dir + "/data/sub", File::mode_Write);
    });
    file_report("open EISDIR", [&] {
        File f(dir, File::mode_Write);
    });
    file_report("open create_Must existing", [&] {
        File f;
        f.open(dir + "/data", File::access_ReadWrite, File::create_Must, 0);
    });
    {
        File f;
        bool created = false;
        f.open(dir + "/wc", created);
        std::printf("  open(was_created) new: %d\n", int(created));
        f.close();
        f.open(dir + "/wc", created);
        std::printf("  open(was_created) again: %d\n", int(created));
    }
    // exists / is_dir / remove / move / copy / times.
    std::printf("  exists %d %d %d is_dir %d %d %d\n", int(File::exists(dir + "/data")),
                int(File::exists(dir + "/nope")), int(File::exists(dir + "/data/x")), int(File::is_dir(dir)),
                int(File::is_dir(dir + "/data")), int(File::is_dir(dir + "/nope")));
    file_report("exists ELOOP", [&] {
        symlink((dir + "/loop").c_str(), (dir + "/loop").c_str());
        File::exists(dir + "/loop");
    });
    file_report("is_dir ELOOP", [&] {
        File::is_dir(dir + "/loop");
    });
    unlink((dir + "/loop").c_str());
    std::printf("  try_remove %d %d\n", int(File::try_remove(dir + "/wc")), int(File::try_remove(dir + "/wc")));
    file_report("remove missing", [&] {
        File::remove(dir + "/wc");
    });
    file_report("try_remove dir", [&] {
        File::try_remove(dir);
    });
    file_report("move missing", [&] {
        File::move(dir + "/missing", dir + "/x");
    });
    file_report("move onto non-empty dir", [&] {
        mkdir((dir + "/full").c_str(), 0755);
        mkdir((dir + "/full/x").c_str(), 0755);
        mkdir((dir + "/empty_d").c_str(), 0755);
        File::move(dir + "/empty_d", dir + "/full");
    });
    file_report("move file onto dir", [&] {
        File::move(dir + "/data", dir + "/full");
    });
    File::move(dir + "/other", dir + "/other2");
    std::printf("  moved exists %d %d\n", int(File::exists(dir + "/other")), int(File::exists(dir + "/other2")));
    {
        std::string big = dir + "/big";
        {
            File f(big, File::mode_Write);
            std::string content(10000, '\0');
            for (size_t i = 0; i < content.size(); ++i)
                content[i] = char(i * 7);
            f.write(0, content.data(), content.size());
        }
        alloc_begin();
        bool c1 = File::copy(big, dir + "/big2", false);
        alloc_end("copy new");
        alloc_begin();
        bool c2 = File::copy(big, dir + "/big2", false);
        alloc_end("copy no overwrite");
        bool c3 = File::copy(dir + "/data", dir + "/big2", true);
        std::printf("  copy %d %d %d size %lld\n", int(c1), int(c2), int(c3),
                    (long long)File::get_size_static(dir + "/big2"));
        file_report("copy missing", [&] {
            File::copy(dir + "/missing", dir + "/big3", true);
        });
        struct utimbuf t{1234567, 7654321};
        utime(big.c_str(), &t);
        std::printf("  last_write_time %lld free_space>0 %d\n", (long long)File::last_write_time(big),
                    int(File::get_free_space(dir) > 0));
        file_report("last_write_time missing", [&] {
            File::last_write_time(dir + "/missing");
        });
        file_report("get_free_space missing", [&] {
            File::get_free_space(dir + "/missing");
        });
    }
    // resolve / parent_dir.
    {
        std::pair<const char*, const char*> cases[] = {
            {"a", "/x/y"}, {"/abs", "b"}, {"", "dir"}, {"", ""}, {"x", ""},
            {"name_long_long_long_long", "base_dir_that_is_long/"}, {"n", "base_dir_that_is_long"},
            {"abcdefghijklmnopqrstuvw", "b"}, {"abcdefghijklmnopq", "/"}, {"/abcdefghijklmnopqrstuvwxyz", "x"},
        };
        for (auto& [p, b] : cases) {
            std::string ps = p, bs = b;
            alloc_begin();
            std::string r = File::resolve(ps, bs);
            alloc_end("resolve");
            std::printf("  resolve(%s, %s) = %s cap=%zu\n", p, b, r.c_str(), r.capacity());
        }
        for (const char* p : {"", "/", "a", "/a", "a/b", "/a/b/", "a//b//", "\\x\\y", "/abcdefghijklmnopqrstuvwxyz/q",
                              "abcdefghijklmnopqrstuvwxyz0123456789/zz"}) {
            alloc_begin();
            std::string r = File::parent_dir(p);
            alloc_end("parent_dir");
            std::printf("  parent_dir(%s) = %s cap=%zu\n", p, r.c_str(), r.capacity());
        }
    }
    // Directories, DirScanner, for_each.
    {
        std::string root = dir + "/tree";
        std::printf("  try_make_dir %d %d\n", int(try_make_dir(root)), int(try_make_dir(root)));
        file_report("make_dir existing", [&] {
            make_dir(root);
        });
        file_report("try_make_dir missing parent", [&] {
            try_make_dir(dir + "/no/such");
        });
        make_dir(root + "/sub");
        make_dir_recursive(root + "/deep/er/still_deeper_directory_name");
        make_dir_recursive("relative_no_sep");
        make_dir_recursive(root + "/");
        for (std::string n : {"f1", "a_long_file_name_here_ok", "sub/inner", "deep/er/x_file_name_over_thirty_bytes"}) {
            File f(root + "/" + n, File::mode_Write);
        }
        std::vector<std::string> seen;
        alloc_begin();
        bool r = File::for_each(root, [&](const std::string& file, const std::string& d) {
            seen.push_back(d + "|" + file);
            return true;
        });
        alloc_end("for_each");
        std::sort(seen.begin(), seen.end());
        std::printf("  for_each %d:", int(r));
        for (auto& s : seen)
            std::printf(" %s", s.c_str());
        std::printf("\n");
        int count = 0;
        r = File::for_each(root, [&](const std::string&, const std::string&) {
            return ++count < 2;
        });
        std::printf("  for_each stop %d after %d\n", int(r), count);
        file_report("for_each missing", [&] {
            File::for_each(dir + "/missing", [&](const std::string&, const std::string&) {
                return true;
            });
        });
        {
            alloc_begin();
            DirScanner ds(root + "/sub");
            std::string name = "previous value that is long";
            std::vector<std::string> names;
            while (ds.next(name))
                names.push_back(name + "/" + std::to_string(name.capacity()));
            alloc_end("DirScanner");
            std::printf("  scan sub:");
            for (auto& s : names)
                std::printf(" %s", s.c_str());
            std::printf(" name after=[%s]\n", name.c_str());
        }
        {
            DirScanner ds(dir + "/missing", true);
            std::string name;
            std::printf("  scan missing allowed: %d\n", int(ds.next(name)));
        }
        file_report("DirScanner missing", [&] {
            DirScanner ds(dir + "/missing");
        });
        file_report("DirScanner file", [&] {
            DirScanner ds(dir + "/data");
        });
        file_report("try_remove_dir non-empty", [&] {
            try_remove_dir(root);
        });
        std::printf("  try_remove_dir missing %d\n", int(try_remove_dir(dir + "/missing")));
        file_report("remove_dir missing", [&] {
            remove_dir(dir + "/missing");
        });
        file_report("try_remove_dir file", [&] {
            try_remove_dir(dir + "/data");
        });
        alloc_begin();
        bool rr = try_remove_dir_recursive(root);
        alloc_end("try_remove_dir_recursive");
        std::printf("  try_remove_dir_recursive %d exists %d again %d\n", int(rr), int(File::exists(root)),
                    int(try_remove_dir_recursive(root)));
        remove_dir(dir + "/full/x");
        remove_dir(dir + "/full");
        remove_dir(dir + "/empty_d");
    }
    // Maps.
    {
        File f(dir + "/map", File::mode_Write);
        f.resize(3 * page_size());
        {
            File::Map<char> m(f, File::access_ReadWrite, page_size());
            m.get_addr()[1] = 'q';
            m.sync();
            m.flush();
            std::printf("  map size %zu extend %d\n", m.get_size(), int(m.try_extend_to(page_size() * 4)));
            File::Map<char> m2(std::move(m));
            std::printf("  moved map attached %d %d\n", int(m.is_attached()), int(m2.is_attached()));
            File::Map<char> m3;
            m3 = std::move(m2);
            m3.unmap();
            m3.unmap();
            std::printf("  unmapped attached %d size %zu\n", int(m3.is_attached()), m3.get_size());
        }
        {
            File::Map<char> r;
            bool ok = r.try_reserve(f, File::access_ReadWrite, 8 * page_size(), page_size());
            std::printf("  reserve %d extend %d %d extend too far %d\n", int(ok), int(r.try_extend_to(page_size())),
                        int(r.try_extend_to(2 * page_size())), int(r.try_extend_to(9 * page_size())));
            std::printf("  reserved byte %d\n", int(r.get_addr()[0]));
        }
        char b[2];
        f.read(0, b, 2);
        std::printf("  through map: %d\n", int(b[1]));
    }
    // Encryption: read/write through Map<char>, sizes.
    {
        const char key[64] = {1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17};
        File f(dir + "/enc", File::mode_Write);
        f.set_encryption_key(key);
        std::printf("  encryption set %d\n", int(f.get_encryption() != nullptr));
        f.resize(10000);
        std::printf("  enc size %lld raw %lld\n", (long long)f.get_size(),
                    (long long)File::get_size_static(f.get_descriptor()));
        std::string data(9000, 'e');
        for (size_t i = 0; i < data.size(); ++i)
            data[i] = char(i * 13 + 1);
        f.write(100, data.data(), data.size());
        std::string back(9000, '\0');
        size_t n = f.read(100, back.data(), back.size());
        std::printf("  enc rw %zu equal %d\n", n, int(back == data));
        f.prealloc(20000);
        std::printf("  enc prealloc size %lld\n", (long long)f.get_size());
        {
            File::Map<char> r;
            bool ok = r.try_reserve(f, File::access_ReadWrite, 8 * page_size(), 0);
            std::printf("  enc reserve %d extend %d\n", int(ok), int(r.try_extend_to(page_size())));
        }
        f.set_encryption_key(key);
        f.set_encryption_key(nullptr);
        std::printf("  encryption cleared %d\n", int(f.get_encryption() == nullptr));
        f.set_encryption_key(key);
    }
    // Terminations.
    report_terminate("read detached", [] {
        File f;
        char b[1];
        f.read(0, b, 1);
    });
    report_terminate("write detached", [] {
        File f;
        f.write(0, "a", 1);
    });
    for (int which = 0; which < 8; ++which) {
        static const char* names[] = {"get_size", "resize", "prealloc", "prealloc_if_supported",
                                      "seek", "sync", "lock", "is_same_file"};
        report_terminate(names[which], [which] {
            File f;
            switch (which) {
                case 0: f.get_size(); break;
                case 1: f.resize(1); break;
                case 2: f.prealloc(1); break;
                case 3: f.prealloc_if_supported(0, 1); break;
                case 4: f.seek(1); break;
                case 5: f.sync(); break;
                case 6: f.lock(); break;
                case 7: f.is_same_file(f); break;
            }
        });
    }
    report_terminate("is_same_file other detached", [&] {
        File f(dir + "/data", File::mode_Read), g;
        f.is_same_file(g);
    });
    report_terminate("lock twice", [&] {
        File f(dir + "/data", File::mode_Read);
        f.lock();
        f.lock();
    });
    report_terminate("open twice", [&] {
        File f(dir + "/data", File::mode_Read);
        f.open(dir + "/data", File::mode_Read);
    });
    report_terminate("unlock fails", [&] {
        File f(dir + "/data", File::mode_Read);
        f.lock();
        g_flock_unlock_fails = true;
        f.unlock();
    });
    report_terminate("close unlock fails", [&] {
        File f(dir + "/data", File::mode_Read);
        f.lock();
        g_flock_unlock_fails = true;
        f.close();
    });
    report_terminate("close bad fd", [&] {
        File f(dir + "/data", File::mode_Read);
        ::close(f.get_descriptor());
        f.close();
    });

    try_remove_dir_recursive(dir);
    std::printf("  cleaned %d\n", int(!File::exists(dir)));
}

namespace {
// util/encrypted_file_mapping.cpp: the page cipher, the page-state machine
// across several mappings of one file, every decryption-failure path, and
// the encrypted bytes themselves (the IVs are counters, so two stacks doing
// the same writes produce the same file).
int g_evp_ctx_new_fails = 0;
int g_evp_init_fails = 0;
} // namespace
extern "C" EVP_CIPHER_CTX* EVP_CIPHER_CTX_new()
{
    using F = EVP_CIPHER_CTX* (*)();
    static F next = reinterpret_cast<F>(dlsym(RTLD_NEXT, "EVP_CIPHER_CTX_new"));
    if (g_evp_ctx_new_fails)
        return nullptr;
    return next();
}
extern "C" int EVP_CipherInit_ex(EVP_CIPHER_CTX* ctx, const EVP_CIPHER* type, ENGINE* impl, const unsigned char* key,
                                 const unsigned char* iv, int enc)
{
    using F = int (*)(EVP_CIPHER_CTX*, const EVP_CIPHER*, ENGINE*, const unsigned char*, const unsigned char*, int);
    static F next = reinterpret_cast<F>(dlsym(RTLD_NEXT, "EVP_CipherInit_ex"));
    if (g_evp_init_fails)
        return 0;
    return next(ctx, type, impl, key, iv, enc);
}
namespace {
struct ProbeObserver final : realm::util::WriteObserver {
    int calls = 0;
    int true_after = 0; // answers false for the first `true_after` calls
    bool no_concurrent_writer_seen() override
    {
        return ++calls > true_after;
    }
};
struct ProbeMarker final : realm::util::WriteMarker {
    std::string log;
    void mark(uint64_t pos) override
    {
        log += "m" + std::to_string(pos) + ",";
    }
    void unmark() override
    {
        log += "u,";
    }
};

uint64_t efm_hash(const void* p, size_t n)
{
    uint64_t h = 1469598103934665603ull;
    auto b = static_cast<const unsigned char*>(p);
    for (size_t i = 0; i < n; ++i)
        h = (h ^ b[i]) * 1099511628211ull;
    return h;
}

void efm_file(const char* what, int fd)
{
    struct stat st;
    fstat(fd, &st);
    std::string data(size_t(st.st_size), '\0');
    if (pread(fd, data.data(), data.size(), 0) != ssize_t(data.size()))
        check(false, "efm pread");
    std::printf("  %s: file size %lld hash %016llx\n", what, (long long)st.st_size,
                (unsigned long long)efm_hash(data.data(), data.size()));
}

// DecryptionFailed's what() ends with a backtrace (different on each stack):
// print its first line only.
template <class F>
void efm_report(const char* what, F&& f)
{
    try {
        f();
        std::printf("  %s: no exception\n", what);
    }
    catch (const realm::FileAccessError& e) {
        std::string w = e.what();
        std::printf("  %s: %s code=%d errno=%d path=[%s] what1=\"%s\"\n", what, typeid(e).name(), int(e.code()),
                    e.get_errno(), std::string(e.get_path()).c_str(), w.substr(0, w.find('\n')).c_str());
    }
    catch (const std::exception& e) {
        std::printf("  %s: %s what=\"%s\"\n", what, typeid(e).name(), e.what());
    }
}

void encrypted_file_mapping_checks()
{
    using namespace realm::util;
    std::printf("encrypted_file_mapping:\n");
    for (long long s : {0LL, 1LL, 4095LL, 4096LL, 4097LL, 64 * 4096LL, 64 * 4096LL + 1, 65 * 4096LL, 1LL << 30}) {
        std::printf("  data_size_to_encrypted_size(%lld) = %lld\n", s, (long long)data_size_to_encrypted_size(s));
    }
    for (long long s : {0LL, 4096LL, 8192LL, 8193LL, 65 * 4096LL, 66 * 4096LL, 130 * 4096LL + 5, 1LL << 30}) {
        std::printf("  encrypted_size_to_data_size(%lld) = %lld\n", s, (long long)encrypted_size_to_data_size(s));
    }

    char dirbuf[] = "/tmp/refm_XXXXXX";
    if (!mkdtemp(dirbuf)) {
        check(false, "efm mkdtemp");
        return;
    }
    const std::string path = std::string(dirbuf) + "/enc";
    int fd = ::open(path.c_str(), O_RDWR | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) {
        check(false, "efm open");
        return;
    }
    char key[64];
    for (int i = 0; i < 64; ++i)
        key[i] = char(i * 7 + 3);

    constexpr size_t P = 4096;
    constexpr size_t N = 70; // two IV blocks
    auto page_buf = [](size_t pages) {
        return static_cast<char*>(std::aligned_alloc(P, pages * P));
    };
    char* buf1 = page_buf(N + 8);
    char* buf2 = page_buf(8);
    char* buf3 = page_buf(N + 8);
    std::memset(buf1, 0, (N + 8) * P);
    std::memset(buf2, 0, 8 * P);
    std::memset(buf3, 0, (N + 8) * P);

    alloc_begin();
    auto ef = std::make_unique<EncryptedFile>(key, fd);
    alloc_end("EncryptedFile");
    std::printf("  get_key matches %d\n", int(std::memcmp(ef->get_key(), key, 64) == 0));

    alloc_begin();
    auto m1 = ef->add_mapping(0, buf1, N * P, File::access_ReadWrite);
    alloc_end("add_mapping rw");
    ProbeMarker marker;
    m1->set_marker(&marker);

    // An empty file: every page is uninitialised, allowed when writing.
    alloc_begin();
    m1->read_barrier(buf1, N * P, true);
    alloc_end("read_barrier(to_modify) empty file");
    for (size_t i = 0; i < N * P; ++i)
        buf1[i] = char((i * 31) ^ (i >> 12));
    alloc_begin();
    m1->write_barrier(buf1 + 100, N * P - 200);
    m1->flush(false);
    alloc_end("write_barrier + flush");
    std::printf("  marker: %zu bytes hash %016llx first [%.40s]\n", marker.log.size(),
                (unsigned long long)efm_hash(marker.log.data(), marker.log.size()), marker.log.c_str());
    m1->sync();
    efm_file("after first flush", fd);
    std::printf("  index %zu offset %u contains(69) %d contains(70) %d\n",
                m1->get_local_index_of_address(buf1 + 5 * P + 17), unsigned(m1->get_offset_of_address(buf1 + 17)),
                int(m1->contains_page(69)), int(m1->contains_page(70)));

    // A second mapping of part of the file: copied from the up-to-date pages.
    alloc_begin();
    auto m2 = ef->add_mapping(64 * P, buf2, 6 * P, File::access_ReadOnly);
    alloc_end("add_mapping ro");
    m2->read_barrier(buf2, 6 * P, false);
    std::printf("  m2 copy matches %d\n", int(std::memcmp(buf2, buf1 + 64 * P, 6 * P) == 0));

    // Another EncryptedFile on the same fd: real decryption.
    auto ef2 = std::make_unique<EncryptedFile>(key, fd);
    alloc_begin();
    auto m3 = ef2->add_mapping(0, buf3, N * P, File::access_ReadOnly);
    m3->read_barrier(buf3, N * P, false);
    alloc_end("decrypting read_barrier");
    std::printf("  m3 decrypt matches %d\n", int(std::memcmp(buf3, buf1, N * P) == 0));

    // Rewrite page 65 (and part of 66) through m1: m2 gets the bytes at once.
    std::string old65(P, '\0');
    if (pread(fd, old65.data(), P, off_t(data_size_to_encrypted_size(65 * P))) != ssize_t(P))
        check(false, "efm pread old65");
    m1->read_barrier(buf1 + 65 * P + 10, P, true);
    for (size_t i = 10; i < P + 10; ++i)
        buf1[65 * P + i] = char(i * 5 + 1);
    m1->write_barrier(buf1 + 65 * P + 10, P);
    std::printf("  m2 sees write %d\n", int(std::memcmp(buf2 + P, buf1 + 65 * P, 2 * P) == 0));
    m1->flush(true);
    efm_file("after page 65 rewrite", fd);

    // ef2's view is stale until marked: then the changed page is re-read and an
    // unchanged one is just re-validated.
    alloc_begin();
    ef2->mark_data_as_possibly_stale();
    m3->read_barrier(buf3 + 65 * P, 2 * P, false);
    m3->read_barrier(buf3 + 3 * P, 1, false);
    alloc_end("stale re-read");
    std::printf("  m3 after stale check matches %d\n", int(std::memcmp(buf3, buf1, N * P) == 0));

    // Growth: page states and IV tables.
    alloc_begin();
    m1->extend_to(0, (N + 6) * P);
    alloc_end("extend_to N+6");
    alloc_begin();
    m1->extend_to(0, 140 * P);
    alloc_end("extend_to 140");
    alloc_begin();
    m1->extend_to(0, (N + 8) * P);
    alloc_end("extend_to shrink");
    m1->read_barrier(buf1 + N * P, 8 * P, true);
    for (size_t i = 0; i < 8 * P; ++i)
        buf1[N * P + i] = char(i ^ 0x5a);
    m1->write_barrier(buf1 + N * P, 3 * P);
    alloc_begin();
    m1->set(buf1, (N + 8) * P, 0); // flushes first
    alloc_end("set");
    efm_file("after extend + set", fd);

    // Failure paths through fresh EncryptedFiles (nothing cached).
    auto fresh_read = [&](const char* what, size_t page, size_t pages, bool to_modify, ProbeObserver* obs = nullptr) {
        auto e = std::make_unique<EncryptedFile>(key, fd);
        auto m = e->add_mapping(0, buf3, (N + 8) * P, File::access_ReadOnly);
        if (obs)
            m->set_observer(obs);
        std::memset(buf3 + page * P, 0x11, pages * P);
        efm_report(what, [&] {
            m->read_barrier(buf3 + page * P, pages * P, to_modify);
        });
        std::printf("    page hash %016llx\n", (unsigned long long)efm_hash(buf3 + page * P, pages * P));
    };
    fresh_read("never written page", 75, 1, false);
    fresh_read("never written page, to_modify", 75, 1, true);
    fresh_read("written pages", 64, 9, false);

    const off_t pos5 = off_t(data_size_to_encrypted_size(5 * P));
    const off_t pos65 = off_t(data_size_to_encrypted_size(65 * P));
    std::string saved5(P, '\0'), saved65(P, '\0');
    pread(fd, saved5.data(), P, pos5);
    pread(fd, saved65.data(), P, pos65);

    // A write whose data never reached the disk: the old IV is restored.
    pwrite(fd, old65.data(), P, pos65);
    fresh_read("interrupted rewrite (old data)", 65, 1, false);
    pwrite(fd, saved65.data(), P, pos65);

    // Corruption of a page written once (iv2 == 0) and of one written twice.
    std::string bad = saved5;
    bad[123] ^= 1;
    pwrite(fd, bad.data(), P, pos5);
    fresh_read("corrupt page written once", 5, 1, false);
    fresh_read("corrupt page written once, to_modify", 5, 1, true);
    bad = saved65;
    bad[7] ^= 0x80;
    pwrite(fd, bad.data(), P, pos65);
    fresh_read("corrupt page written twice", 65, 1, false);
    fresh_read("corrupt page written twice, to_modify", 65, 1, true);
    {
        ProbeObserver obs;
        obs.true_after = 1000;
        fresh_read("corrupt page, concurrent writer", 65, 1, false, &obs);
        std::printf("    observer calls %d\n", obs.calls);
        ProbeObserver obs2;
        obs2.true_after = 3;
        fresh_read("corrupt page, writer goes away", 65, 1, false, &obs2);
        std::printf("    observer calls %d\n", obs2.calls);
        ProbeObserver obs3;
        obs3.true_after = 1;
        fresh_read("good page, concurrent writer", 66, 1, false, &obs3);
        std::printf("    observer calls %d\n", obs3.calls);
    }
    // A zeroed page (file shrunk and regrown): stale HMACs are accepted.
    std::string zeros(P, '\0');
    pwrite(fd, zeros.data(), P, pos65);
    fresh_read("zeroed page", 65, 1, false);

    // try_read_block's diagnostics go to std::cerr.
    {
        std::ostringstream err;
        auto old_buf = std::cerr.rdbuf(err.rdbuf());
        auto old_flags = std::cerr.flags();
        AESCryptor c(key);
        c.set_data_size(200 * P);
        std::string dst(P, '\0');
        for (long long pg : {3LL, 5LL, 65LL, 75LL, 300LL}) {
            c.try_read_block(fd, pg * long(P), dst.data());
            err << "  dst " << std::hex << efm_hash(dst.data(), P) << "\n";
        }
        pwrite(fd, old65.data(), P, pos65);
        c.try_read_block(fd, 65 * long(P), dst.data());
        err << "  dst " << std::hex << efm_hash(dst.data(), P) << "\n";
        std::cerr.rdbuf(old_buf);
        std::cerr.flags(old_flags);
        std::printf("  try_read_block:\n%s", err.str().c_str());
    }
    pwrite(fd, saved5.data(), P, pos5);
    pwrite(fd, saved65.data(), P, pos65);

    // A truncated last page reads as end of file.
    {
        struct stat st;
        fstat(fd, &st);
        if (ftruncate(fd, st.st_size - 100) != 0)
            check(false, "efm ftruncate");
        fresh_read("truncated last page", N + 2, 1, false);
        fresh_read("truncated last page, to_modify", N + 2, 1, true);
    }

    // Destruction: a dirty read-write mapping flushes; removal from the middle
    // of the mapping list.
    m1->read_barrier(buf1 + 2 * P, 1, true);
    buf1[2 * P] ^= 0x7f;
    m1->write_barrier(buf1 + 2 * P, 1);
    alloc_begin();
    m2.reset();
    alloc_end("~mapping (ro)");
    alloc_begin();
    m1.reset();
    alloc_end("~mapping (rw, dirty)");
    efm_file("after destroying the dirty mapping", fd);
    m3.reset();
    alloc_begin();
    ef2.reset();
    ef.reset();
    alloc_end("~EncryptedFile x2");

    // OpenSSL failures.
    g_evp_ctx_new_fails = 1;
    efm_report("EVP_CIPHER_CTX_new fails", [&] {
        EncryptedFile e(key, fd);
    });
    g_evp_ctx_new_fails = 0;
    report_terminate("EVP_CipherInit_ex fails (noexcept crypt)", [&] {
        g_evp_init_fails = 1;
        AESCryptor c(key);
        c.set_data_size(P);
        c.write(fd, 0, buf1, nullptr);
    });

    ::close(fd);
    std::free(buf1);
    std::free(buf2);
    std::free(buf3);
    std::filesystem::remove_all(dirbuf);
}
} // namespace

// --- group_writer.cpp ---
// GroupWriter runs on every commit; the diff-test traces never grow a file
// past 1 MB, so compaction (evacuation, backoff, "New logical size"), the
// in-memory writer and the version-pinned free-list entries (backdate) are
// driven here. Each commit prints the free-space figures, the evacuation
// stage, the file size and hash, and the hash of the allocation sequence.
// DBLogger prefixes "DB: <id> Thread <tid>: ", and the id comes from the DB's
// heap address, so its digit count differs between the two probe executables.
// The prefixed message's buffer sizes (msg.size() + 1) are therefore masked out
// of the allocation fingerprint. A fixed array: recording must not allocate.
static size_t g_gw_log_lens[32];
static size_t g_gw_log_nlens = 0;

static bool gw_is_log_len(size_t n)
{
    for (size_t i = 0; i < g_gw_log_nlens; ++i)
        if (g_gw_log_lens[i] == n)
            return true;
    return false;
}

namespace {
struct GwLogger : realm::util::Logger {
    void do_log(const realm::util::LogCategory&, Level level, const std::string& msg) override
    {
        if (!gw_is_log_len(msg.size() + 1) && g_gw_log_nlens < 32)
            g_gw_log_lens[g_gw_log_nlens++] = msg.size() + 1;
        if (msg.find("ompaction") == std::string::npos && msg.find("logical size") == std::string::npos)
            return;
        // Drop "DB: <hash> Thread <id>: ".
        std::string m = msg;
        auto t = m.find(" Thread ");
        if (m.rfind("DB: ", 0) == 0 && t != std::string::npos) {
            auto c = m.find(": ", t);
            if (c != std::string::npos)
                m = m.substr(c + 2);
        }
        std::printf("    log %d %s\n", int(level), m.c_str());
    }
};
} // namespace

static uint64_t gw_file_fnv(const std::string& path, size_t& size)
{
    Fnv h;
    size = 0;
    FILE* f = std::fopen(path.c_str(), "rb");
    if (!f)
        return 0;
    int c;
    while ((c = std::fgetc(f)) != EOF) {
        h.add(uint64_t(uint8_t(c)));
        ++size;
    }
    std::fclose(f);
    return h.h;
}

static uint64_t gw_alloc_fnv()
{
    // Tokens are "<sign><size> "; a size recorded by GwLogger hashes as "L".
    Fnv h;
    size_t i = 0;
    while (i < g_alloc_len) {
        size_t j = i + 1;
        size_t n = 0;
        while (j < g_alloc_len && g_alloc_buf[j] >= '0' && g_alloc_buf[j] <= '9')
            n = n * 10 + size_t(g_alloc_buf[j++] - '0');
        h.add(uint64_t(uint8_t(g_alloc_buf[i])));
        if (gw_is_log_len(n)) {
            h.add(uint64_t('L'));
        }
        else {
            for (size_t k = i + 1; k < j; ++k)
                h.add(uint64_t(uint8_t(g_alloc_buf[k])));
        }
        for (; j < g_alloc_len && g_alloc_buf[j] == ' '; ++j)
            h.add(uint64_t(' '));
        i = j;
    }
    return h.h;
}

static void gw_report(const char* what, realm::DB& db, const std::string& path, bool file)
{
    size_t free_space = 0, used_space = 0, locked = 0;
    db.get_stats(free_space, used_space, &locked);
    size_t fsize = 0;
    uint64_t fh = file ? gw_file_fnv(path, fsize) : 0;
    std::printf("  %s: free %zu used %zu locked %zu stage %d file %zu fnv %016llx allocs %zu fnv %016llx\n", what,
                free_space, used_space, locked, int(db.get_evacuation_stage()), fsize, (unsigned long long)fh,
                g_alloc_len, (unsigned long long)gw_alloc_fnv());
}

static void gw_phase(const char* label, const std::string& path, bool in_memory)
{
    using namespace realm;
    std::printf(" %s\n", label);
    auto logger = std::make_shared<GwLogger>();
    logger->set_level_threshold(util::Logger::Level::detail);
    DBOptions opts;
    opts.logger = logger;
    auto db = in_memory ? DB::create_in_memory(make_in_realm_history(), path, opts)
                        : DB::create(make_in_realm_history(), path, opts);
    ColKey cb, ci;
    {
        auto wt = db->start_write();
        auto t = wt->add_table("class_Blob");
        cb = t->add_column(type_Binary, "b");
        ci = t->add_column(type_Int, "i");
        wt->commit();
    }
    std::vector<char> blob(8000);
    {
        auto wt = db->start_write();
        auto t = wt->get_table("class_Blob");
        for (int r = 0; r < 400; ++r) {
            for (size_t k = 0; k < blob.size(); ++k)
                blob[k] = char((r * 31 + k * 7) & 0xff);
            t->create_object().set(cb, BinaryData(blob.data(), blob.size())).set(ci, r);
        }
        alloc_begin();
        wt->commit();
        g_alloc_log = false;
    }
    gw_report("grow", *db, path, !in_memory);
    // Pin the grown version while the rows are deleted: their space stays
    // locked until the reader goes away (m_not_free_in_file, backdate).
    auto pinned = db->start_read();
    {
        auto wt = db->start_write();
        auto t = wt->get_table("class_Blob");
        for (int r = 0; r < 360; ++r)
            t->get_object(0).remove();
        alloc_begin();
        wt->commit();
        g_alloc_log = false;
    }
    gw_report("shrink (pinned)", *db, path, !in_memory);
    // Readers pin a chain of versions while the same objects are rewritten,
    // then the middle ones go away: the blocks they kept are backdated to
    // the older free-lists that already covered them (backdate()).
    {
        std::vector<TransactionRef> readers;
        for (int k = 0; k < 8; ++k) {
            readers.push_back(db->start_read());
            auto wt = db->start_write();
            auto t = wt->get_table("class_Blob");
            for (int j = 0; j < 3; ++j) {
                auto o = t->get_object(size_t(j));
                o.set(ci, o.get<int64_t>(ci) + 1);
            }
            if (k % 3 == 2)
                t->get_object(t->size() - 1).remove();
            wt->commit();
        }
        gw_report("pinned chain", *db, path, !in_memory);
        for (int k = 1; k < 7; ++k)
            readers[size_t(k)] = nullptr;
        for (int k = 0; k < 3; ++k) {
            auto wt = db->start_write();
            auto t = wt->get_table("class_Blob");
            auto o = t->get_object(size_t(k));
            o.set(ci, o.get<int64_t>(ci) + 1);
            alloc_begin();
            wt->commit();
            g_alloc_log = false;
            char what[32];
            std::snprintf(what, sizeof what, "backdate %d", k);
            gw_report(what, *db, path, !in_memory);
        }
    }
    pinned = nullptr;
    int last_stage = -1;
    for (int c = 0; c < 120; ++c) {
        auto wt = db->start_write();
        auto t = wt->get_table("class_Blob");
        auto o = t->get_object(size_t(c) % t->size());
        o.set(ci, o.get<int64_t>(ci) + 1000);
        alloc_begin();
        wt->commit();
        g_alloc_log = false;
        int stage = int(db->get_evacuation_stage());
        if (c < 8 || c % 25 == 0 || stage != last_stage) {
            char what[32];
            std::snprintf(what, sizeof what, "commit %d", c);
            gw_report(what, *db, path, !in_memory);
        }
        last_stage = stage;
    }
    db->close();
}

// The file hashes need a fixed address-space layout: the oracle itself
// writes a few bytes of recycled heap (pointer material) into array padding
// at compaction (JOURNAL, "oracle heap leak"), as in the diff-test, which
// runs under `setarch -R` for the same reason. So the phases run in a child
// re-executed with ADDR_NO_RANDOMIZE.
static void group_writer_child()
{
    char dirbuf[] = "/tmp/rgw_XXXXXX";
    if (!mkdtemp(dirbuf)) {
        check(false, "gw mkdtemp");
        return;
    }
    gw_phase("file", std::string(dirbuf) + "/gw.realm", false);
    gw_phase("in-memory", std::string(dirbuf) + "/gwm.realm", true);
    std::fflush(stdout);
}

void group_writer_checks()
{
    std::printf("group_writer:\n");
    std::fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) {
        check(false, "gw fork");
        return;
    }
    if (pid == 0) {
        if (personality(ADDR_NO_RANDOMIZE) == -1)
            _exit(126);
        setenv("RGW_CHILD", "1", 1);
        execl("/proc/self/exe", "unwind_probe", static_cast<char*>(nullptr));
        _exit(127);
    }
    int st = 0;
    pid_t w;
    do {
        w = waitpid(pid, &st, 0);
    } while (w < 0 && errno == EINTR);
    check(w == pid && WIFEXITED(st) && WEXITSTATUS(st) == 0, "gw child");
}

// ---- alloc_slab.cpp ----
//
// SlabAlloc is reached by every trace, but only through DB's happy path. Here
// the free-block lists, slab growth, the translation tables, the read-only
// free list, the header validation messages and the attach modes are driven
// directly, and the allocation sequence of each phase is hashed.

static void as_state(const char* what, realm::SlabAlloc& a)
{
    std::printf("  %s: total %zu allocated %zu commit %zu state %d baseline %zu tts %zu slabs", what,
                a.get_total_size(), a.get_allocated_size(), a.get_commit_size(), int(a.m_free_space_state),
                size_t(a.m_baseline.load()), a.m_translation_table_size);
    for (auto& s : a.m_slabs)
        std::printf(" [%zu %zu]", s.ref_end, s.size);
    std::printf(" blocks");
    for (auto& [sz, fb] : a.m_block_map) {
        std::printf(" %d:", sz);
        auto p = fb;
        do {
            std::printf("%zu,", p->ref);
            p = p->next;
        } while (p != fb);
    }
    std::printf(" ro");
    for (auto& [r, s] : a.m_free_read_only)
        std::printf(" %zu+%zu", r, s);
    std::printf(" old_tr");
    for (auto& t : a.m_old_translations)
        std::printf(" %llu/%zu", (unsigned long long)t.replaced_at_version, t.translation_count);
    std::printf(" total_slab %zu\n", realm::SlabAlloc::get_total_slab_size());
}

static void as_allocs(const char* what)
{
    g_alloc_log = false;
    std::printf("    allocs %s: %zu fnv %016llx\n", what, g_alloc_len, (unsigned long long)gw_alloc_fnv());
}

template <class F>
static void as_try(const char* label, const std::string& dir, F f)
{
    alloc_begin();
    try {
        f();
        as_allocs(label);
        std::printf("  %s: ok\n", label);
    }
    catch (const realm::Exception& e) {
        as_allocs(label);
        std::printf("  %s: %s code %d what \"%s\"\n", label, typeid(e).name(), int(e.code()),
                    fifo_scrub(e.what(), dir).c_str());
        if (auto fe = dynamic_cast<const realm::FileAccessError*>(&e))
            std::printf("    path \"%s\" errno %d\n", fifo_scrub(std::string(fe->get_path()), dir).c_str(),
                        fe->get_errno());
    }
    catch (const std::exception& e) {
        as_allocs(label);
        std::printf("  %s: %s what \"%s\"\n", label, typeid(e).name(), e.what());
    }
    catch (const realm::SlabAlloc::Retry&) {
        as_allocs(label);
        std::printf("  %s: SlabAlloc::Retry\n", label);
    }
    catch (...) {
        as_allocs(label);
        std::printf("  %s: other %s\n", label, abi::__cxa_current_exception_type()->name());
    }
}

static uint32_t g_as_seed = 12345;
static size_t as_rand(size_t n)
{
    g_as_seed = g_as_seed * 1103515245u + 12345u;
    return (g_as_seed >> 8) % n;
}

static void as_write_file(const std::string& path, const std::string& bytes, size_t total = 0)
{
    FILE* f = std::fopen(path.c_str(), "wb");
    std::fwrite(bytes.data(), 1, bytes.size(), f);
    std::fclose(f);
    if (total)
        (void)truncate(path.c_str(), off_t(total));
}

static std::string as_header(uint64_t top0, uint64_t top1, const char* mn, uint8_t f0, uint8_t f1, uint8_t flags)
{
    std::string h(24, '\0');
    std::memcpy(&h[0], &top0, 8);
    std::memcpy(&h[8], &top1, 8);
    std::memcpy(&h[16], mn, 4);
    h[20] = char(f0);
    h[21] = char(f1);
    h[23] = char(flags);
    return h;
}

static void as_churn(realm::SlabAlloc& a, const char* label)
{
    using namespace realm;
    std::vector<MemRef> live;
    Fnv h;
    bool translated = true;
    alloc_begin();
    for (int round = 0; round < 6; ++round) {
        for (int i = 0; i < 120; ++i) {
            size_t sz = 8 * (1 + as_rand(round == 3 ? 40000 : 300));
            MemRef m = a.alloc(sz);
            translated = translated && a.translate(m.get_ref()) == m.get_addr();
            NodeHeader::set_capacity_in_header(sz, m.get_addr());
            h.add(m.get_ref());
            live.push_back(m);
        }
        for (size_t i = 0; i < live.size();) {
            if (as_rand(3) == 0) {
                a.free_(live[i]);
                live.erase(live.begin() + i);
            }
            else
                ++i;
        }
        for (size_t i = 0; i < live.size(); i += 7) {
            size_t cap = NodeHeader::get_capacity_from_header(live[i].get_addr());
            size_t nsz = 8 * (1 + as_rand(500));
            MemRef m = a.realloc_(live[i].get_ref(), live[i].get_addr(), std::min(cap, nsz), nsz);
            NodeHeader::set_capacity_in_header(nsz, m.get_addr());
            h.add(m.get_ref());
            live[i] = m;
        }
    }
    as_allocs(label);
    check(translated, "as translate");
    std::printf("  %s refs fnv %016llx live %zu\n", label, (unsigned long long)h.h, live.size());
    as_state(label, a);
    while (!live.empty()) {
        size_t i = as_rand(live.size());
        a.free_(live[i]);
        live.erase(live.begin() + i);
    }
}

static void alloc_slab_checks()
{
    using namespace realm;
    std::printf("alloc_slab:\n");
    char tmpl[] = "/tmp/unwind_asXXXXXX";
    std::string dir = mkdtemp(tmpl);

    // Empty attachment: slab growth, free-block lists, fast-mapping tables.
    {
        alloc_begin();
        SlabAlloc a;
        a.attach_empty();
        as_allocs("attach_empty");
        as_state("empty", a);
        as_churn(a, "churn");
        as_state("all freed", a);
        a.init_mapping_management(3);
        alloc_begin();
        a.purge_old_mappings(2, 4);
        as_allocs("purge 2");
        as_state("purged 2", a);
        alloc_begin();
        a.reset_free_space_tracking();
        as_allocs("reset");
        as_state("reset", a);
        as_churn(a, "churn2");
        alloc_begin();
        a.purge_old_mappings(4, 5);
        as_allocs("purge 4");
        as_state("purged 4", a);
        // Free-space tracking lost / busy critical section.
        a.m_free_space_state = SlabAlloc::free_space_Invalid;
        as_try("alloc invalid", dir, [&] {
            a.alloc(64);
        });
        as_try("consolidate invalid", dir, [&] {
            a.consolidate_free_read_only();
        });
        as_try("get_free_read_only invalid", dir, [&] {
            a.get_free_read_only();
        });
        a.m_free_space_state = SlabAlloc::free_space_Clean;
        reinterpret_cast<std::atomic<bool>*>(&a.changes)->store(true);
        as_try("alloc busy", dir, [&] {
            a.alloc(64);
        });
        reinterpret_cast<std::atomic<bool>*>(&a.changes)->store(false);
        alloc_begin();
        a.detach();
        as_allocs("detach");
        as_state("detached", a);
    }

    // User buffers: header validation and the read-only free list.
    {
        auto buf_case = [&](const char* label, std::string bytes) {
            SlabAlloc a;
            as_try(label, dir, [&] {
                ref_type top = a.attach_buffer(bytes.data(), bytes.size());
                std::printf("    top %zu\n", top);
            });
        };
        buf_case("buf too small", std::string(16, 'x'));
        buf_case("buf odd size", as_header(0, 0, "T-DB", 0, 0, 0) + "abc");
        buf_case("buf mnemonic", as_header(8, 0, "XXXX", 9, 0, 0) + std::string(8, '\0'));
        buf_case("buf unaligned top", as_header(12, 0, "T-DB", 24, 0, 0) + std::string(8, '\0'));
        buf_case("buf top outside", as_header(0, 64, "T-DB", 24, 24, 1) + std::string(8, '\0'));
        buf_case("buf streaming small", as_header(~0ull, 0, "T-DB", 24, 0, 0) + std::string(8, '\0'));
        std::string footer(16, '\0');
        uint64_t ftop = 24, cookie = 0x3034125237E526C8ULL, bad = 77;
        std::memcpy(&footer[0], &ftop, 8);
        std::memcpy(&footer[8], &bad, 8);
        buf_case("buf bad cookie", as_header(~0ull, 0, "T-DB", 24, 0, 0) + std::string(8, '\0') + footer);
        std::memcpy(&footer[8], &cookie, 8);
        buf_case("buf streaming", as_header(~0ull, 0, "T-DB", 24, 0, 0) + std::string(8, '\0') + footer);
        std::string s = as_header(~0ull, 0, "T-DB", 24, 0, 0) + std::string(8, '\0') + footer;
        std::printf("  get_top_ref streaming %zu plain %zu\n", SlabAlloc::get_top_ref(s.data(), s.size()),
                    SlabAlloc::get_top_ref(as_header(16, 40, "T-DB", 0, 0, 1).data(), 24));

        // A buffer of fake nodes; frees below the baseline go to the
        // read-only free list and are merged with their neighbours.
        std::vector<char> b(4096, 0);
        std::string hd = as_header(0, 0, "T-DB", 24, 24, 0);
        std::memcpy(b.data(), hd.data(), 24);
        SlabAlloc a;
        a.attach_buffer(b.data(), b.size());
        a.m_free_space_state = SlabAlloc::free_space_Dirty;
        auto node = [&](size_t ref, size_t n) {
            char* p = b.data() + ref;
            NodeHeader::set_wtype_in_header(NodeHeader::wtype_Ignore, p);
            NodeHeader::set_width_in_header(1, p);
            NodeHeader::set_size_in_header(n, p);
        };
        size_t frees[][2] = {{512, 40}, {1024, 56}, {256, 8}, {576, 100}, {448, 48}, {1088, 8}, {2048, 1000},
                             {320, 24}, {3072, 16}, {768, 200}, {400, 40}};
        alloc_begin();
        for (auto& f : frees) {
            node(f[0], f[1]);
            a.free_(f[0], b.data() + f[0]);
        }
        as_allocs("ro frees");
        as_state("ro", a);
        std::printf("  consolidate %zu\n", a.consolidate_free_read_only());
        a.detach();
    }

    // In-memory buffers.
    {
        alloc_begin();
        SlabAlloc a;
        a.init_in_memory_buffer();
        as_allocs("in-memory");
        as_state("in-memory", a);
        alloc_begin();
        a.resize_file(4096);
        a.resize_file(64 * 1024 * 1024 + 4096);
        a.update_reader_view(64 * 1024 * 1024 + 4096);
        as_allocs("in-memory grow");
        as_state("in-memory grow", a);
        std::printf("  file size %zu pos %td %td\n", a.get_file_size(),
                    a.translate_memory_pos(100) - a.m_virtual_file_buffer[0].addr,
                    a.translate_memory_pos(64 * 1024 * 1024 + 8) - a.m_virtual_file_buffer[1].addr);
        as_churn(a, "in-memory churn");
        a.detach();
    }

    // Files.
    {
        std::string good = as_header(0, 0, "T-DB", 24, 0, 0);
        auto file_case = [&](const char* label, const std::string& name, const std::string* bytes, size_t total,
                             auto setup) {
            std::string path = dir + "/" + name;
            if (bytes)
                as_write_file(path, *bytes, total);
            SlabAlloc a;
            SlabAlloc::Config cfg;
            setup(cfg);
            as_try(label, dir, [&] {
                ref_type top = a.attach_file(path, cfg);
                std::printf("    top %zu clear %d baseline %zu mappings %zu file %zu streaming %d fmt %d\n", top,
                            int(cfg.clear_file), a.get_baseline(), a.m_mappings.size(), a.get_file_size(),
                            int(a.is_file_on_streaming_form()), a.get_committed_file_format_version());
                as_state("    attached", a);
                bool realigned = a.align_filesize_for_mmap(top, cfg);
                std::printf("    align %d attached %d\n", int(realigned), int(a.is_attached()));
            });
        };
        auto none = [](SlabAlloc::Config&) {};
        file_case("file missing", "missing.realm", nullptr, 0, [](SlabAlloc::Config& c) {
            c.no_create = true;
        });
        file_case("file new", "new.realm", nullptr, 0, none);
        std::string empty;
        file_case("file ro empty", "empty.realm", &empty, 0, [](SlabAlloc::Config& c) {
            c.read_only = true;
        });
        std::string junk(4096, 'j');
        file_case("file junk", "junk.realm", &junk, 0, none);
        file_case("file junk cleared", "junk2.realm", &junk, 0, [](SlabAlloc::Config& c) {
            c.is_shared = c.session_initiator = c.clear_file_on_error = true;
        });
        std::string small(10, 's');
        file_case("file small", "small.realm", &small, 0, none);
        file_case("file unaligned", "unaligned.realm", &good, 4104, none);
        file_case("file unaligned shared", "unaligned2.realm", &good, 4104, [](SlabAlloc::Config& c) {
            c.is_shared = true;
        });
        file_case("file big", "big.realm", &good, 64 * 1024 * 1024 + 8192, none);

        // Streaming form: attach, then convert the header in place.
        std::string sf = as_header(~0ull, 0, "T-DB", 24, 0, 0) + std::string(40, '\0');
        std::string ft(16, '\0');
        uint64_t ftop = 24, cookie = 0x3034125237E526C8ULL;
        std::memcpy(&ft[0], &ftop, 8);
        std::memcpy(&ft[8], &cookie, 8);
        sf += ft;
        std::string spath = dir + "/stream.realm";
        as_write_file(spath, sf);
        {
            SlabAlloc a;
            SlabAlloc::Config cfg;
            cfg.is_shared = cfg.session_initiator = true;
            as_try("file streaming", dir, [&] {
                ref_type top = a.attach_file(spath, cfg);
                std::printf("    top %zu streaming %d\n", top, int(a.is_file_on_streaming_form()));
                a.convert_from_streaming_form(top);
                std::printf("    streaming %d\n", int(a.is_file_on_streaming_form()));
            });
            size_t sz = 0;
            std::printf("  stream file %zu fnv %016llx\n", sz,
                        (unsigned long long)gw_file_fnv(spath, sz));
        }

        // Two sections: a cross-over mapping at the boundary.
        {
            std::string bpath = dir + "/xover.realm";
            as_write_file(bpath, good, 2 * 64 * 1024 * 1024 + 4096);
            SlabAlloc a;
            SlabAlloc::Config cfg;
            as_try("file xover", dir, [&] {
                a.attach_file(bpath, cfg);
                as_state("    xover", a);
                auto& txl = a.m_ref_translation_ptr.load()[0];
                a.get_or_add_xover_mapping(txl, 0, 64 * 1024 * 1024 - 16, 64);
                a.get_or_add_xover_mapping(txl, 0, 64 * 1024 * 1024 - 16, 64);
                std::printf("    xover base %zu mapped %d entry %d\n", txl.xover_mapping_base,
                            int(txl.xover_mapping_addr.load() != nullptr),
                            int(a.m_mappings[0].xover_mapping.is_attached()));
                a.reset_free_space_tracking();
                a.alloc(64);
                as_state("    xover alloc", a);
            });
        }
    }
    std::string cmd = "rm -rf " + dir;
    check(std::system(cmd.c_str()) == 0, "as cleanup");
}

// ---- group.cpp ----
//
// Every trace opens a Group through DB and compacts through Group::write, but
// the table catalogue errors, the accessor recycler, the in-memory/buffer/file
// constructors, write_to_mem, the schema-change parse in advance_transact, the
// top-array validation messages and the pk-table helper are driven here. The
// written bytes are hashed, so this runs in a child without ASLR (heap bits
// reach node padding, see group_writer_checks).

static void gr_tables(const char* what, realm::Group& g)
{
    std::printf("  %s: size %zu attached %d used %zu tables", what, g.size(), int(g.is_attached()),
                g.is_attached() ? g.get_used_space() : size_t(0));
    for (auto k : g.get_table_keys())
        std::printf(" %u:%s", unsigned(k.value), std::string(g.get_table_name(k)).c_str());
    std::printf(" allocs %zu fnv %016llx\n", g_alloc_len, (unsigned long long)gw_alloc_fnv());
}

static std::string g_gr_dir;

template <class F>
static void gr_try(const char* label, F f)
{
    alloc_begin();
    try {
        f();
        g_alloc_log = false;
        std::printf("  %s: ok allocs %zu fnv %016llx\n", label, g_alloc_len, (unsigned long long)gw_alloc_fnv());
    }
    catch (const realm::Exception& e) {
        g_alloc_log = false;
        std::printf("  %s: %s code %d what \"%s\" allocs %zu fnv %016llx\n", label, typeid(e).name(), int(e.code()),
                    fifo_scrub(e.what(), g_gr_dir).c_str(), g_alloc_len, (unsigned long long)gw_alloc_fnv());
    }
    catch (const std::exception& e) {
        g_alloc_log = false;
        std::printf("  %s: %s what \"%s\" allocs %zu fnv %016llx\n", label, typeid(e).name(), e.what(), g_alloc_len,
                    (unsigned long long)gw_alloc_fnv());
    }
}

static uint64_t gr_bytes_fnv(const char* p, size_t n)
{
    Fnv h;
    for (size_t i = 0; i < n; ++i)
        h.add(uint64_t(uint8_t(p[i])));
    return h.h;
}

static void group_child()
{
    using namespace realm;
    char tmpl[] = "/tmp/unwind_grXXXXXX";
    std::string dir = mkdtemp(tmpl);
    g_gr_dir = dir;

    // In-memory group: the catalogue and its errors.
    alloc_begin();
    auto g = std::make_unique<Group>();
    g_alloc_log = false;
    gr_tables("empty", *g);
    TableKey ka, kb, kp;
    ColKey ci, cs, cl, cpk;
    gr_try("add tables", [&] {
        ka = g->add_table("class_A")->get_key();
        kb = g->add_table("class_B", Table::Type::Embedded)->get_key();
        auto p = g->add_table_with_primary_key("class_P", type_String, "id", true);
        kp = p->get_key();
        cpk = p->get_primary_key_column();
        auto a = g->get_table(ka);
        ci = a->add_column(type_Int, "i");
        cs = a->add_column(type_String, "s");
        cl = a->add_column(*p, "link");
        for (int i = 0; i < 40; ++i) {
            auto o = a->create_object();
            o.set(ci, int64_t(i * 7));
            o.set(cs, std::string(size_t(i % 20), char('a' + i % 26)));
        }
        p->create_object_with_primary_key(StringData("k1"));
        p->create_object_with_primary_key(StringData());
    });
    gr_tables("populated", *g);
    gr_try("add duplicate", [&] { g->add_table("class_A"); });
    gr_try("add too long", [&] { g->add_table(std::string(64, 'x')); });
    gr_try("add pk duplicate", [&] { g->add_table_with_primary_key("class_A", type_Int, "pk"); });
    gr_try("get_or_add existing", [&] { g->get_or_add_table("class_A"); });
    gr_try("get_or_add new", [&] { g->get_or_add_table("class_C"); });
    gr_try("get_or_add pk", [&] {
        auto t = g->get_or_add_table_with_primary_key("class_Q", type_Int, "pk");
        std::printf("    pk table %s\n", std::string(t->get_name()).c_str());
    });
    gr_try("get bad key", [&] { g->get_table(TableKey(4711)); });
    gr_try("find/has", [&] {
        std::printf("    has A %d has Z %d find B %u\n", int(g->has_table("class_A")), int(g->has_table("class_Z")),
                    unsigned(g->find_table("class_B").value));
        std::printf("    get Z null %d\n", int(!g->get_table("class_Z")));
    });
    gr_try("rename to existing", [&] { g->rename_table("class_C", "class_A"); });
    gr_try("rename missing", [&] { g->rename_table("class_Z", "class_Y"); });
    gr_try("rename", [&] { g->rename_table("class_C", "class_Renamed"); });
    gr_try("remove link target", [&] { g->remove_table("class_P"); });
    gr_try("remove missing", [&] { g->remove_table("class_Nope"); });
    gr_try("remove bad key", [&] { g->remove_table(TableKey(999)); });
    gr_try("remove", [&] { g->remove_table("class_Renamed"); });
    gr_tables("after edits", *g);

    // ObjLink lookups.
    gr_try("get_object", [&] {
        auto a = g->get_table(ka);
        auto k = a->begin()->get_key();
        Obj o = g->get_object(ObjLink(ka, k));
        std::printf("    i %lld\n", (long long)o.get<int64_t>(ci));
        Obj m = g->try_get_object(ObjLink(ka, ObjKey(123456)));
        std::printf("    try missing valid %d\n", int(bool(m)));
        g->get_object(ObjLink(ka, ObjKey(123456)));
    });
    gr_try("get_object bad table", [&] { g->get_object(ObjLink(TableKey(999), ObjKey(0))); });
    gr_try("validate_primary_columns", [&] { g->validate_primary_columns(); });

    // Serialise: write_to_mem, write(path), write(ostream), reopen.
    BinaryData mem;
    gr_try("write_to_mem", [&] {
        mem = g->write_to_mem();
        std::printf("    size %zu fnv %016llx\n", mem.size(), (unsigned long long)gr_bytes_fnv(mem.data(), mem.size()));
    });
    std::string path = dir + "/g.realm";
    gr_try("write path", [&] {
        g->write(path);
        size_t n = 0;
        uint64_t h = gw_file_fnv(path, n);
        std::printf("    size %zu fnv %016llx\n", n, (unsigned long long)h);
    });
    gr_try("write path exists", [&] { g->write(path); });
    gr_try("write path version", [&] {
        std::string p2 = dir + "/g2.realm";
        g->write(p2, nullptr, 17, true);
        size_t n = 0;
        uint64_t h = gw_file_fnv(p2, n);
        std::printf("    size %zu fnv %016llx\n", n, (unsigned long long)h);
        Group g7(p2);
        std::printf("    top %zu free %zu hsize %zu\n", g7.m_top.size(), Group::get_free_space_size(g7.m_top),
                    Group::get_history_size(g7.m_top));
    });
    gr_try("write ostream", [&] {
        std::ostringstream os;
        g->write(os, true);
        std::string b = os.str();
        std::printf("    size %zu fnv %016llx\n", b.size(), (unsigned long long)gr_bytes_fnv(b.data(), b.size()));
    });
    gr_try("open buffer", [&] {
        Group g2(mem, false);
        gr_tables("buffer", g2);
        std::printf("    equal %d\n", int(g2 == *g));
        auto pk = g2.get_table("class_P");
        std::printf("    pk rows %zu\n", pk->size());
    });
    gr_try("open file", [&] {
        Group g3(path);
        gr_tables("file", g3);
        std::printf("    equal %d hist %d sync %llu\n", int(g3 == *g), g3.get_history_schema_version(),
                    (unsigned long long)g3.get_sync_file_id());
    });
    gr_try("open missing", [&] { Group g4(dir + "/missing.realm"); });
    gr_try("open garbage buffer", [&] {
        static char junk[64] = "this is not a realm file at all, nope";
        Group g5(BinaryData(junk, sizeof junk), false);
    });
    gr_try("open owned buffer", [&] {
        BinaryData copy = g->write_to_mem();
        Group g6(copy, true);
        gr_tables("owned", g6);
    });
    gr_try("compare differ", [&] {
        Group a, b;
        a.add_table("class_X");
        b.add_table("class_Y");
        std::printf("    equal %d\n", int(a == b));
        b.remove_table("class_Y");
        b.add_table("class_X");
        std::printf("    equal %d\n", int(a == b));
    });
    std::free(const_cast<char*>(mem.data()));

    // pk-table helper (realm-core's pre-v10 "pk" table layout).
    gr_try("pk table", [&] {
        auto pkt = g->add_table("pk");
        auto ct = pkt->add_column(type_String, "pk_table");
        auto cp = pkt->add_column(type_String, "pk_property");
        auto o1 = pkt->create_object();
        o1.set(ct, "P");
        o1.set(cp, "id");
        auto o2 = pkt->create_object();
        o2.set(ct, "A");
        o2.set(cp, "s");
        auto o3 = pkt->create_object();
        o3.set(ct, "a_rather_long_class_name_here");
        o3.set(cp, "nothing");
        auto o4 = pkt->create_object();
        o4.set(ct, "A");
        o4.set(cp, "i");
        g->add_table("class_a_rather_long_class_name_here");
        auto m = g->get_primary_key_columns_from_pk_table(pkt);
        std::printf("    entries %zu\n", m.size());
        for (auto& [t, c] : m)
            std::printf("    %s -> %lld\n", std::string(t->get_name()).c_str(), (long long)c.value);
    });
    gr_try("pk table missing class", [&] {
        auto pkt = g->get_table("pk");
        auto o = pkt->create_object();
        o.set(pkt->get_column_key("pk_table"), "Missing");
        g->get_primary_key_columns_from_pk_table(pkt);
    });

    // Accessor recycler: many tables removed in one go (> 100 recycled).
    gr_try("recycler", [&] {
        Group r;
        std::vector<TableKey> keys;
        for (int i = 0; i < 130; ++i)
            keys.push_back(r.add_table(util::format("class_T%1", i))->get_key());
        for (int i = 0; i < 130; i += 2)
            r.remove_table(keys[i]);
        for (int i = 0; i < 20; ++i)
            r.add_table(util::format("class_U%1", i))->add_column(type_Int, "x");
        gr_tables("recycled", r);
    });
    g.reset();

    // validate_top_array messages.
    {
        SlabAlloc alloc;
        alloc.attach_empty();
        auto top_case = [&](const char* label, std::vector<int64_t> vals, std::optional<size_t> fs,
                            std::optional<uint64_t> ver) {
            Array top(alloc);
            top.create(Array::type_HasRefs);
            for (auto v : vals)
                top.add(v);
            gr_try(label, [&] { Group::validate_top_array(top, alloc, fs, ver); });
            top.destroy();
        };
        alloc.m_baseline.store(4096);
        top_case("top size 4", {8, 16, 1 + 2 * 64, 1}, {}, {});
        top_case("top size 2 opt", {8, 16}, 128, 9);
        top_case("top ok", {8, 16, 1 + 2 * 64}, {}, {});
        top_case("top bad logical", {8, 16, 1 + 2 * 9000}, 77, {});
        top_case("top bad names ref", {0, 16, 1 + 2 * 64}, {}, 3);
        top_case("top unaligned", {8, 12, 1 + 2 * 64}, 64, 5);
        top_case("top beyond", {8, 1024, 1 + 2 * 64}, {}, {});
        top_case("top 12", {8, 16, 1 + 2 * 64, 0, 0, 0, 0, 0, 0, 0, 0, 0}, {}, {});
        top_case("top 13", {8, 16, 1 + 2 * 64, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0}, 1, 2);
        alloc.detach();
    }

    // read_only_version_check on buffer-attached allocators.
    {
        Group src;
        src.add_table("class_RO");
        BinaryData img = src.write_to_mem();
        auto ro_case = [&](const char* label, int fmt, bool zero_top) {
            std::string bytes(img.data(), img.size());
            int sel = bytes[23] & 1;
            if (fmt >= 0)
                bytes[16 + 4 + sel] = char(fmt);
            SlabAlloc a;
            gr_try(label, [&] {
                ref_type top = a.attach_buffer(bytes.data(), bytes.size());
                std::printf("    v %d\n", Group::read_only_version_check(a, zero_top ? 0 : top, dir + "/ro.realm"));
            });
        };
        ro_case("ro current", -1, false);
        ro_case("ro v0 empty", 0, true);
        ro_case("ro v0 top", 0, false);
        ro_case("ro v23", 23, false);
        std::free(const_cast<char*>(img.data()));
    }

    // History helpers on a fresh group.
    gr_try("history", [&] {
        Group h;
        h.prepare_top_for_history(Replication::hist_SyncClient, 3, 99);
        Array hist(h.m_alloc);
        hist.create(Array::type_Normal);
        for (int i = 0; i < 300; ++i)
            hist.add(i * 1000);
        h.m_top.set(Group::s_hist_ref_ndx, hist.get_ref());
        std::printf("    hist %d sync %llu hsize %zu top %zu\n", h.get_history_schema_version(),
                    (unsigned long long)h.get_sync_file_id(), Group::get_history_size(h.m_top), h.m_top.size());
        _impl::History::version_type v;
        int ht, hv;
        Group::get_version_and_history_info(h.m_top, v, ht, hv);
        std::printf("    v %llu type %d ver %d\n", (unsigned long long)v, ht, hv);
        h.prepare_top_for_history(Replication::hist_SyncClient, 3, 99);
        h.clear_history();
        std::printf("    cleared top %zu ref %zu\n", h.m_top.size(), size_t(h.m_top.get(Group::s_hist_ref_ndx)));
        h.m_top.truncate(3);
        h.prepare_top_for_history(Replication::hist_InRealm, 1, 0);
        std::printf("    top %zu\n", h.m_top.size());
    });

    // advance_transact: schema-change detection by parsing the history.
    {
        std::string dbp = dir + "/adv.realm";
        auto db = DB::create(make_in_realm_history(), dbp);
        auto rt = db->start_read();
        int notified = 0;
        rt->set_schema_change_notification_handler([&] {
            ++notified;
        });
        auto step = [&](const char* label, auto&& fn) {
            {
                auto wt = db->start_write();
                fn(*wt);
                wt->commit();
            }
            gr_try(label, [&] {
                rt->advance_read();
                std::printf("    notified %d tables %zu\n", notified, rt->size());
            });
        };
        step("adv add table", [](Transaction& t) {
            t.add_table("class_Adv")->add_column(type_Int, "v");
        });
        step("adv data only", [](Transaction& t) {
            auto tb = t.get_table("class_Adv");
            for (int i = 0; i < 50; ++i)
                tb->create_object().set("v", int64_t(i));
            tb->begin()->set("v", int64_t(-5));
            tb->remove_object(tb->begin()->get_key());
        });
        step("adv collections", [](Transaction& t) {
            auto tb = t.get_table("class_Adv");
            auto cl = tb->add_column_list(type_Int, "l");
            auto cd = tb->add_column_dictionary(type_Int, "d");
            auto cst = tb->add_column_set(type_String, "st");
            auto cm = tb->add_column(type_Mixed, "m", true);
            auto o = tb->create_object();
            auto l = o.get_list<int64_t>(cl);
            for (int i = 0; i < 5; ++i)
                l.add(i);
            l.move(0, 3);
            l.set(1, 77);
            l.remove(2);
            auto d = o.get_dictionary(cd);
            d.insert("short", 1);
            d.insert(std::string(300, 'k'), 2);
            d.insert("short", 3);
            d.erase("short");
            auto s = o.get_set<String>(cst);
            s.insert("x");
            s.insert("y");
            s.erase("x");
            o.set_collection(cm, CollectionType::List);
            auto ml = o.get_list_ptr<Mixed>(cm);
            ml->insert_collection(0, CollectionType::Dictionary);
            auto md = ml->get_dictionary(0);
            md->insert("z", 5);
            l.clear();
            d.clear();
            s.clear();
        });
        step("adv rename/erase column", [](Transaction& t) {
            auto tb = t.get_table("class_Adv");
            tb->rename_column(tb->get_column_key("v"), "w");
            tb->remove_column(tb->get_column_key("l"));
        });
        step("adv rename/remove table", [](Transaction& t) {
            t.add_table("class_Tmp");
            t.rename_table("class_Tmp", "class_Tmp2");
            t.remove_table("class_Tmp2");
        });
        rt->set_schema_change_notification_handler(nullptr);
        step("adv no handler", [](Transaction& t) {
            t.add_table("class_Late");
        });
    }
    std::filesystem::remove_all(dir);
}

void group_checks()
{
    std::printf("group:\n");
    std::fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) {
        check(false, "group fork");
        return;
    }
    if (pid == 0) {
        if (personality(ADDR_NO_RANDOMIZE) == -1)
            _exit(126);
        setenv("RGROUP_CHILD", "1", 1);
        execl("/proc/self/exe", "unwind_probe", static_cast<char*>(nullptr));
        _exit(127);
    }
    int st = 0;
    pid_t w;
    do {
        w = waitpid(pid, &st, 0);
    } while (w < 0 && errno == EINTR);
    check(w == pid && WIFEXITED(st) && WEXITSTATUS(st) == 0, "group child");
}

// ---- cluster_tree.cpp (unit 86) -------------------------------------------
// Paths the traces never reach: depth-2 trees (> 65536 rows), merges and root
// collapse on erase, Iterator go/+=/++ over deleted objects, clear() with every
// kind of outgoing link, enumerate_string_column, dump_objects and the errors.
// Runs in a child without ASLR so write_to_mem hashes are stable.
static void ct_tree(const char* label, realm::Group& g, realm::TableKey k)
{
    auto t = g.get_table(k);
    size_t n = 0;
    int64_t sum = 0;
    t->traverse_clusters([&](const realm::Cluster* c) {
        n += c->node_size();
        sum += int64_t(c->get_offset());
        return realm::IteratorControl::AdvanceToNext;
    });
    std::printf("    %s: size %zu leaves-rows %zu offsets %lld\n", label, t->size(), n, (long long)sum);
}

static void ct_mem(realm::Group& g)
{
    auto mem = g.write_to_mem();
    std::printf("    mem %zu fnv %016llx\n", mem.size(),
                (unsigned long long)gr_bytes_fnv(mem.data(), mem.size()));
    std::free(const_cast<char*>(mem.data()));
}

static void ct_backlinks(realm::Group& g, realm::TableKey ka, realm::TableKey kb)
{
    auto a = g.get_table(ka);
    auto b = g.get_table(kb);
    std::printf("    backlinks");
    for (auto c : a->get_column_keys()) {
        auto t = c.get_type();
        if (t != realm::col_type_Link && t != realm::col_type_Mixed)
            continue;
        size_t n = 0;
        for (auto& o : *b)
            n += o.get_backlink_count(*a, c);
        std::printf(" %s=%zu", std::string(a->get_column_name(c)).c_str(), n);
    }
    std::printf("\n");
}

static void cluster_tree_child()
{
    using namespace realm;
    // write_to_mem copies malloc'd array memory, padding included (the oracle
    // heap leak, see JOURNAL). The two probe binaries differ in size, so even
    // without ASLR their heaps start at different addresses and stale heap
    // pointers in that padding differ. Fill every fresh allocation with a
    // fixed byte so the padding is the same on both stacks.
    mallopt(M_PERTURB, 0x5a);
    g_gr_dir = "/nonexistent";
    Group g;
    TableKey kbig, ka, kb;
    ColKey cv, ci, cs, cl, cll, cls, cld, cm, cml, cmx;
    gr_try("deep tree", [&] {
        auto t = g.add_table("class_Big");
        kbig = t->get_key();
        cv = t->add_column(type_Int, "v");
        for (int64_t i = 0; i < 70000; ++i)
            t->create_object(ObjKey(i * 3)).set(cv, i);
        ct_tree("70000", g, kbig);
        ct_mem(g);
    });
    gr_try("iterator", [&] {
        auto t = g.get_table(kbig);
        auto it = t->begin();
        it += 1000;
        std::printf("    +1000 key %lld\n", (long long)it->get_key().value);
        ++it;
        std::printf("    ++ key %lld\n", (long long)it->get_key().value);
        it.go(66000);
        std::printf("    go 66000 key %lld v %lld\n", (long long)it->get_key().value,
                    (long long)it->get<int64_t>(cv));
        auto it2 = it + 5;
        std::printf("    +5 key %lld\n", (long long)it2->get_key().value);
        it += -65999;
        std::printf("    -65999 key %lld\n", (long long)it->get_key().value);
        // Delete what the iterator points at, then advance past it.
        t->remove_object(it->get_key());
        ++it;
        std::printf("    after delete ++ key %lld\n", (long long)it->get_key().value);
        std::printf("    get_object(5) %lld ndx %zu\n", (long long)t->get_object(5).get_key().value,
                    t->get_object_ndx(ObjKey(300)));
        it += 100000;
        std::printf("    end %d\n", int(it == t->end()));
    });
    gr_try("iterator deref deleted", [&] {
        auto t = g.get_table(kbig);
        auto it = t->begin();
        t->remove_object(it->get_key());
        (void)it->get_key();
        std::printf("    deref ok\n");
        (void)it->get<int64_t>(cv);
    });
    gr_try("iterator go out of bounds", [&] {
        auto t = g.get_table(kbig);
        auto it = t->begin();
        it.go(t->size());
    });
    gr_try("get missing", [&] { g.get_table(kbig)->get_object(ObjKey(1)); });
    gr_try("try missing", [&] {
        auto t = g.get_table(kbig);
        std::printf("    valid 1 %d valid 9 %d\n", int(t->is_valid(ObjKey(1))), int(t->is_valid(ObjKey(9))));
    });
    gr_try("insert duplicate", [&] { g.get_table(kbig)->create_object(ObjKey(9)); });
    gr_try("erase many", [&] {
        auto t = g.get_table(kbig);
        // Every other run of 300 keys: leaves empty out and siblings merge.
        for (int64_t i = 0; i < 70000; ++i)
            if ((i / 300) % 2 == 0 && t->is_valid(ObjKey(i * 3)))
                t->remove_object(ObjKey(i * 3));
        ct_tree("half", g, kbig);
        ct_mem(g);
        for (int64_t i = 0; i < 70000; i += 7)
            if (t->is_valid(ObjKey(i * 3)))
                t->remove_object(ObjKey(i * 3));
        ct_tree("sparse", g, kbig);
        ct_mem(g);
    });
    gr_try("erase all", [&] {
        auto t = g.get_table(kbig);
        std::vector<ObjKey> keys;
        for (auto& o : *t)
            keys.push_back(o.get_key());
        for (size_t i = keys.size(); i-- > 0;)
            t->remove_object(keys[i]);
        ct_tree("empty", g, kbig);
        ct_mem(g);
        t->create_object(ObjKey(5)).set(cv, 5);
        ct_tree("one", g, kbig);
    });
    gr_try("links", [&] {
        auto b = g.add_table("class_B");
        kb = b->get_key();
        auto a = g.add_table("class_A");
        ka = a->get_key();
        ci = a->add_column(type_Int, "i");
        cs = a->add_column(type_String, "s");
        cl = a->add_column(*b, "l");
        cll = a->add_column_list(*b, "ll");
        cls = a->add_column_set(*b, "ls");
        cld = a->add_column_dictionary(*b, "ld");
        cm = a->add_column(type_Mixed, "m", true);
        cml = a->add_column_list(type_Mixed, "ml", true);
        cmx = a->add_column_dictionary(type_Mixed, "md", true);
        b->add_column(type_Int, "x");
        for (int i = 0; i < 40; ++i)
            b->create_object().set("x", int64_t(i));
        for (int i = 0; i < 600; ++i) {
            auto o = a->create_object();
            o.set(ci, int64_t(i));
            o.set(cs, std::string(i % 3 == 0 ? "red" : (i % 3 == 1 ? "green" : "blue")));
            ObjKey tk = b->get_object(size_t(i % 40)).get_key();
            if (i % 2)
                o.set(cl, tk);
            if (i % 3 == 0) {
                o.get_linklist(cll).add(tk);
                o.get_linklist(cll).add(b->get_object(size_t((i + 1) % 40)).get_key());
            }
            if (i % 4 == 0)
                o.get_linkset(cls).insert(tk);
            if (i % 5 == 0)
                o.get_dictionary(cld).insert("k", tk);
            if (i % 6 == 0)
                o.set(cm, Mixed(ObjLink(kb, tk)));
            if (i % 7 == 0)
                o.get_list<Mixed>(cml).add(Mixed(ObjLink(kb, tk)));
            if (i % 8 == 0)
                o.get_dictionary(cmx).insert("t", Mixed(ObjLink(kb, tk)));
        }
        ct_tree("A", g, ka);
        ct_backlinks(g, ka, kb);
        ct_mem(g);
    });
    gr_try("enumerate", [&] {
        auto a = g.get_table(ka);
        a->enumerate_string_column(cs);
        std::printf("    enumerated %d s0 %s\n", int(a->is_enumerated(cs)),
                    std::string(a->begin()->get<StringData>(cs)).c_str());
        ct_mem(g);
    });
    gr_try("clear source", [&] {
        auto a = g.get_table(ka);
        a->clear();
        ct_backlinks(g, ka, kb);
        ct_tree("A", g, ka);
        ct_mem(g);
    });
    gr_try("clear target", [&] {
        auto a = g.get_table(ka);
        auto b = g.get_table(kb);
        for (int i = 0; i < 30; ++i) {
            auto o = a->create_object();
            ObjKey tk = b->get_object(size_t(i)).get_key();
            o.set(cl, tk);
            o.get_linklist(cll).add(tk);
            o.set(cm, Mixed(ObjLink(kb, tk)));
        }
        b->clear();
        size_t n = 0;
        for (auto& o : *a)
            n += o.get_linklist(cll).size() + size_t(!o.is_null(cl)) + size_t(!o.is_null(cm));
        std::printf("    remaining links %zu\n", n);
        ct_mem(g);
    });
    gr_try("dump", [&] {
        Group g2;
        auto t = g2.add_table("class_D");
        auto c = t->add_column(type_Int, "v");
        for (int i = 0; i < 258; ++i)
            t->create_object(ObjKey(i * 2)).set(c, int64_t(i));
        std::fflush(stdout);
        t->dump_objects();
        std::cout.flush();
    });
}

void cluster_tree_checks()
{
    std::printf("cluster_tree:\n");
    std::fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) {
        check(false, "cluster_tree fork");
        return;
    }
    if (pid == 0) {
        if (personality(ADDR_NO_RANDOMIZE) == -1)
            _exit(126);
        setenv("RCT_CHILD", "1", 1);
        // tcache hands out reused chunks without the M_PERTURB fill.
        setenv("GLIBC_TUNABLES", "glibc.malloc.tcache_count=0", 1);
        execl("/proc/self/exe", "unwind_probe", static_cast<char*>(nullptr));
        _exit(127);
    }
    int st = 0;
    pid_t w;
    do {
        w = waitpid(pid, &st, 0);
    } while (w < 0 && errno == EINTR);
    check(w == pid && WIFEXITED(st) && WEXITSTATUS(st) == 0, "cluster_tree child");
}

// ---- cluster.cpp (unit 93) -------------------------------------------------
// Every column type through create/insert_row/insert_column/remove_column/
// move (leaf split in the middle)/erase/dump_objects, FieldValues sorting with
// duplicate column keys, string enum leaves, cascades through embedded
// objects, tombstones, and the errors. Runs in a child without ASLR so
// write_to_mem hashes are stable.
static void cl_dump(realm::TableRef t)
{
    std::fflush(stdout);
    t->dump_objects();
    std::cout.flush();
}

static void cl_backlinks(realm::Group& g, realm::TableKey ka, realm::TableKey kb, realm::ColKey cl,
                         realm::ColKey cm)
{
    auto a = g.get_table(ka);
    auto b = g.get_table(kb);
    size_t nl = 0, nm = 0;
    for (auto& o : *b) {
        nl += o.get_backlink_count(*a, cl);
        nm += o.get_backlink_count(*a, cm);
    }
    std::printf("    backlinks l=%zu m=%zu\n", nl, nm);
}

static void cluster_child()
{
    using namespace realm;
    mallopt(M_PERTURB, 0x5a);
    g_gr_dir = "/nonexistent";
    Group g;
    TableKey ka, kb, ke;
    std::vector<ColKey> cols;
    ColKey cl, cm, ce, cs, cil, csl, cn;
    gr_try("FieldValues", [&] {
        auto t = g.add_table("class_FV");
        std::vector<ColKey> c;
        for (int i = 0; i < 20; ++i)
            c.push_back(t->add_column(type_Int, std::string("c") + std::to_string(i).c_str()));
        // 40 values, duplicate columns in a scrambled order: exercises the
        // introsort partition and the order equal keys end up in.
        FieldValues fv{{c[7], 1}, {c[3], 2}, {c[7], 3}, {c[19], 4}, {c[0], 5}, {c[3], 6}, {c[11], 7},
                       {c[7], 8}, {c[2], 9}, {c[15], 10}, {c[3], 11}, {c[0], 12}, {c[19], 13}, {c[5], 14},
                       {c[7], 15}, {c[1], 16}, {c[11], 17}, {c[3], 18}, {c[9], 19}, {c[7], 20}, {c[4], 21},
                       {c[13], 22}, {c[0], 23}, {c[3], 24}, {c[17], 25}, {c[7], 26}, {c[6], 27}, {c[3], 28},
                       {c[8], 29}, {c[7], 30}, {c[10], 31}, {c[12], 32}, {c[3], 33}, {c[14], 34}, {c[7], 35},
                       {c[16], 36}, {c[18], 37}, {c[3], 38}, {c[7], 39}, {c[0], 40}};
        fv.insert(c[7], 41);
        fv.insert(c[0], 42);
        fv.insert(c[19], 43, true);
        std::printf("    order");
        for (auto& v : fv)
            std::printf(" %d:%lld%s", int(v.col_key.get_index().val), (long long)v.value.get_int(),
                        v.is_default ? "d" : "");
        std::printf("\n");
        FieldValues small{{c[5], 1}, {c[2], 2}, {c[5], 3}};
        std::printf("    small");
        for (auto& v : small)
            std::printf(" %d:%lld", int(v.col_key.get_index().val), (long long)v.value.get_int());
        std::printf("\n");
        auto o = t->create_object(ObjKey(3), fv);
        std::printf("    c7 %lld c3 %lld c0 %lld\n", (long long)o.get<int64_t>(c[7]), (long long)o.get<int64_t>(c[3]),
                    (long long)o.get<int64_t>(c[0]));
        ct_mem(g);
    });
    gr_try("all types", [&] {
        auto b = g.add_table("class_B");
        kb = b->get_key();
        b->add_column(type_Int, "x");
        auto e = g.add_table("class_E", Table::Type::Embedded);
        ke = e->get_key();
        e->add_column(type_Int, "y");
        auto a = g.add_table("class_A");
        ka = a->get_key();
        for (DataType dt : {type_Int, type_Bool, type_Float, type_Double, type_String, type_Binary, type_Timestamp,
                            type_Decimal, type_ObjectId, type_UUID}) {
            cols.push_back(a->add_column(dt, std::string("n") + std::to_string(int(dt)).c_str(), false));
            cols.push_back(a->add_column(dt, std::string("o") + std::to_string(int(dt)).c_str(), true));
        }
        cm = a->add_column(type_Mixed, "m", true);
        cl = a->add_column(*b, "l");
        ce = a->add_column(*e, "e");
        cs = a->add_column(type_String, "s");
        cil = a->add_column_list(type_Int, "il");
        csl = a->add_column_list(type_String, "sl");
        for (int i = 0; i < 50; ++i)
            b->create_object().set("x", int64_t(i));
        // Keys inserted out of order so the leaf splits in the middle.
        for (int r = 0; r < 300; ++r) {
            int64_t k = (r * 37) % 300 * 2;
            FieldValues fv;
            if (r % 3) {
                fv.insert(cols[1], Mixed(int64_t(r)));
                fv.insert(cols[9], Mixed(StringData(r % 2 ? "odd" : "even")));
                fv.insert(cm, r % 4 ? Mixed(double(r) / 4) : Mixed(ObjLink(kb, b->get_object(size_t(r % 50)).get_key())));
                fv.insert(cl, Mixed(b->get_object(size_t(r % 50)).get_key()));
                fv.insert(cols[0], Mixed(int64_t(-r)));
            }
            auto o = a->create_object(ObjKey(k), fv);
            if (r % 5 == 0) {
                o.set(cols[2], bool(r % 2));
                o.set(cols[4], float(r) / 3);
                o.set(cols[7], double(r) / 7);
                o.set(cols[13], Timestamp(r, r));
                o.set(cols[15], Decimal128(r));
                {
                    char hex[25];
                    std::snprintf(hex, sizeof hex, "%024x", unsigned(r * 2654435761u));
                    o.set(cols[17], ObjectId(hex));
                }
                o.set(cols[19], UUID("01234567-9abc-4def-9012-3456789abc" + std::to_string(10 + r % 90)));
                o.set(cs, std::string(r % 2 ? "red" : "blue"));
                o.get_list<int64_t>(cil).add(r);
                o.get_list<String>(csl).add("x");
                o.create_and_set_linked_object(ce).set("y", int64_t(r));
            }
        }
        ct_tree("A", g, ka);
        cl_backlinks(g, ka, kb, cl, cm);
        ct_mem(g);
    });
    gr_try("insert/remove column", [&] {
        auto a = g.get_table(ka);
        for (DataType dt : {type_Int, type_Bool, type_Float, type_Double, type_String, type_Binary, type_Timestamp,
                            type_Decimal, type_ObjectId, type_UUID, type_Mixed}) {
            auto c1 = a->add_column(dt, std::string("an") + std::to_string(int(dt)).c_str(), false);
            auto c2 = a->add_column(dt, std::string("ao") + std::to_string(int(dt)).c_str(), true);
            a->remove_column(c1);
            cols.push_back(c2);
        }
        auto cl2 = a->add_column_list(type_Int, "al");
        a->add_column_dictionary(type_Int, "ad");
        a->remove_column(cl2);
        ct_mem(g);
    });
    gr_try("enum", [&] {
        auto a = g.get_table(ka);
        a->enumerate_string_column(cs);
        for (int r = 0; r < 300; ++r)
            a->create_object(ObjKey(1 + r * 2)).set(cs, std::string(r % 2 ? "red" : "green"));
        ct_tree("enum", g, ka);
        ct_mem(g);
    });
    gr_try("dump", [&] {
        Group g2;
        auto t = g2.add_table("class_D");
        auto t2 = g2.add_table("class_T");
        t2->create_object(ObjKey(4));
        std::vector<ColKey> c;
        for (DataType dt : {type_Int, type_Bool, type_Float, type_Double, type_String, type_Timestamp, type_Decimal,
                            type_ObjectId, type_UUID, type_Mixed})
            for (bool n : {false, true})
                c.push_back(t->add_column(dt, std::string(n ? "o" : "n") + std::to_string(int(dt)).c_str(), n));
        c.push_back(t->add_column(type_Binary, "bin", true));
        c.push_back(t->add_column(*t2, "lnk"));
        auto il = t->add_column_list(type_Int, "il");
        auto sl = t->add_column_list(type_String, "sl");
        auto bl = t2->add_column(*t, "back");
        for (int i = 0; i < 4; ++i)
            t->create_object(ObjKey(i * 3));
        auto o = t->get_object(ObjKey(3));
        o.set(c[0], int64_t(-7)).set(c[1], int64_t(9)).set(c[2], true).set(c[3], false);
        o.set(c[4], 1.5f).set(c[5], 2.25f).set(c[6], 3.125).set(c[7], -0.5);
        o.set(c[8], "hello").set(c[9], "w\tx");
        o.set(c[10], Timestamp(1700000000, 5)).set(c[11], Timestamp(-3, 0));
        o.set(c[12], Decimal128("1.25")).set(c[13], Decimal128(77));
        o.set(c[14], ObjectId("0123456789abcdef01234567")).set(c[15], ObjectId("fedcba987654321001234567"));
        o.set(c[16], UUID("01234567-89ab-cdef-0123-456789abcdef")).set(c[17], UUID("11234567-89ab-cdef-0123-456789abcdef"));
        o.set(c[19], Mixed("mixed"));
        o.set(c[21], ObjKey(4));
        o.get_list<int64_t>(il).add(5);
        o.get_list<int64_t>(il).add(-6);
        o.get_list<String>(sl).add("s");
        t2->get_object(ObjKey(4)).set(bl, ObjKey(6));
        t->get_object(ObjKey(9)).set(c[18], Mixed(int64_t(12)));
        cl_dump(t);
        cl_dump(t2);
    });
    gr_try("erase", [&] {
        auto a = g.get_table(ka);
        std::vector<ObjKey> keys;
        for (auto& o : *a)
            keys.push_back(o.get_key());
        for (size_t i = 0; i < keys.size(); i += 3)
            a->remove_object(keys[i]);
        ct_tree("erased", g, ka);
        cl_backlinks(g, ka, kb, cl, cm);
        std::printf("    embedded %zu\n", g.get_table(ke)->size());
        ct_mem(g);
    });
    gr_try("erase target", [&] {
        auto b = g.get_table(kb);
        for (size_t i = 0; i < 10; ++i)
            b->remove_object(b->begin()->get_key());
        cl_backlinks(g, ka, kb, cl, cm);
        ct_mem(g);
    });
    gr_try("tombstones", [&] {
        auto a = g.get_table(ka);
        auto b = g.get_table(kb);
        auto bk = b->begin()->get_key();
        b->invalidate_object(bk);
        std::printf("    tombstones after invalidate %zu\n", b->nb_unresolved());
        std::vector<ObjKey> keys;
        for (auto& o : *a)
            keys.push_back(o.get_key());
        for (auto k : keys)
            a->remove_object(k);
        std::printf("    tombstones after erase %zu\n", b->nb_unresolved());
        ct_mem(g);
    });
    gr_try("erase collections", [&] {
        auto b = g.get_table(kb);
        for (int i = 0; i < 20; ++i)
            b->create_object();
        auto t = g.add_table("class_L");
        auto ll = t->add_column_list(*b, "ll");
        auto ls = t->add_column_set(*b, "ls");
        auto ld = t->add_column_dictionary(*b, "ld");
        auto ml = t->add_column_list(type_Mixed, "ml", true);
        auto md = t->add_column_dictionary(type_Mixed, "md", true);
        auto mx = t->add_column(type_Mixed, "mx", true);
        auto il = t->add_column_list(type_Int, "il");
        std::vector<ObjKey> bk;
        for (auto& o : *b)
            bk.push_back(o.get_key());
        for (int i = 0; i < 40; ++i) {
            auto o = t->create_object();
            ObjKey k1 = bk[size_t(i) % bk.size()], k2 = bk[size_t(i + 3) % bk.size()];
            o.get_linklist(ll).add(k1);
            o.get_linklist(ll).add(k2);
            o.get_linkset(ls).insert(k2);
            o.get_dictionary(ld).insert("a", k1);
            o.get_list<Mixed>(ml).add(Mixed(ObjLink(kb, k2)));
            o.get_list<Mixed>(ml).add(Mixed(int64_t(i)));
            o.get_dictionary(md).insert("b", Mixed(ObjLink(kb, k1)));
            if (i % 3 == 0) {
                o.set_collection(mx, CollectionType::List);
                o.get_list_ptr<Mixed>(mx)->add(Mixed(ObjLink(kb, k1)));
            }
            else if (i % 3 == 1) {
                o.set_collection(mx, CollectionType::Dictionary);
                o.get_dictionary_ptr(mx)->insert("c", Mixed(ObjLink(kb, k2)));
            }
            else {
                o.set(mx, Mixed(ObjLink(kb, k2)));
            }
            if (i % 2)
                o.get_list<int64_t>(il).add(i);
        }
        size_t n = 0;
        for (auto& o : *b)
            n += o.get_backlink_count();
        std::printf("    backlinks before %zu\n", n);
        std::vector<ObjKey> keys;
        for (auto& o : *t)
            keys.push_back(o.get_key());
        for (size_t i = 0; i < keys.size(); i += 2)
            t->remove_object(keys[i]);
        n = 0;
        for (auto& o : *b)
            n += o.get_backlink_count();
        std::printf("    backlinks after %zu\n", n);
        ct_mem(g);
    });
    gr_try("compact keys", [&] {
        auto t = g.add_table("class_C");
        cn = t->add_column(type_Int, "v");
        for (int i = 0; i < 10; ++i)
            t->create_object();
        // Still compact (keys 0..9): KeyAlreadyUsed from the compact branch.
        try {
            t->create_object(ObjKey(2));
            std::printf("    dup compact: no exception\n");
        }
        catch (const KeyAlreadyUsed& e) {
            std::printf("    dup compact: code %d what \"%s\"\n", int(e.code()), e.what());
        }
        t->remove_object(ObjKey(9));
        t->remove_object(ObjKey(4));
        t->create_object(ObjKey(20));
        ct_tree("C", g, t->get_key());
        ct_mem(g);
    });
    gr_try("dup in range", [&] { g.get_table("class_C")->create_object(ObjKey(2)); });
    gr_try("dup general", [&] { g.get_table("class_C")->create_object(ObjKey(20)); });
    gr_try("missing", [&] { g.get_table("class_C")->get_object(ObjKey(4)); });
    gr_try("erase missing", [&] { g.get_table("class_C")->remove_object(ObjKey(4)); });
    gr_try("asymmetric mixed", [&] {
        auto as = g.add_table_with_primary_key("class_As", type_Int, "_id", false, Table::Type::TopLevelAsymmetric);
        auto am = as->add_column(type_Mixed, "m", true);
        auto b = g.get_table(kb);
        auto bk = b->create_object().get_key();
        as->create_object_with_primary_key(Mixed(int64_t(1)), FieldValues{{am, Mixed(ObjLink(kb, bk))}});
    });
    gr_try("ephemeral mixed", [&] {
        auto as = g.get_table("class_As");
        auto o = as->create_object_with_primary_key(Mixed(int64_t(2)), FieldValues{});
        auto t = g.add_table("class_M");
        auto m = t->add_column(type_Mixed, "m", true);
        t->create_object(ObjKey(), FieldValues{{m, Mixed(ObjLink(as->get_key(), o.get_key()))}});
    });
    ct_mem(g);
}

void cluster_checks()
{
    std::printf("cluster:\n");
    std::fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) {
        check(false, "cluster fork");
        return;
    }
    if (pid == 0) {
        if (personality(ADDR_NO_RANDOMIZE) == -1)
            _exit(126);
        setenv("RCL_CHILD", "1", 1);
        setenv("GLIBC_TUNABLES", "glibc.malloc.tcache_count=0", 1);
        execl("/proc/self/exe", "unwind_probe", static_cast<char*>(nullptr));
        _exit(127);
    }
    int st = 0;
    pid_t w;
    do {
        w = waitpid(pid, &st, 0);
    } while (w < 0 && errno == EINTR);
    check(w == pid && WIFEXITED(st) && WEXITSTATUS(st) == 0, "cluster child");
}

// ---- dictionary.cpp (unit 94) ----------------------------------------------
// Typed and Mixed dictionaries through insert (overwrite, links, embedded,
// key validation), erase by key/iterator, try_erase, clear, lookups, the
// aggregates, sort/distinct on values and keys, nested collections in Mixed
// (insert_collection, get_dictionary/get_list, deep paths, erase of a nested
// collection), link nullification on target removal, DictionaryLinkValues,
// copy/assign/clone, to_json, and the errors. Runs in a child without ASLR
// so write_to_mem hashes are stable. Dictionary::migrate is reached by
// format-compat (test_upgrade_database_{4,1000}_22).
#include <realm/dictionary.hpp>
#include <realm/obj_list.hpp>

static std::string dc_str(realm::Mixed m)
{
    std::ostringstream os;
    os << m;
    return os.str();
}

static void dc_dump(const char* label, const realm::Dictionary& d)
{
    std::printf("    %s size %zu:", label, d.size());
    for (size_t i = 0; i < d.size(); ++i) {
        auto p = d.get_pair(i);
        std::printf(" %s=%s", dc_str(p.first).c_str(), dc_str(p.second).c_str());
    }
    std::printf("\n");
}

static void dc_opt(const char* what, realm::util::Optional<realm::Mixed> m, size_t aux)
{
    if (m)
        std::printf("    %s %s aux %zu\n", what, dc_str(*m).c_str(), aux);
    else
        std::printf("    %s none aux %zu\n", what, aux);
}

static void dc_aggs(const char* label, const realm::CollectionBase& c)
{
    std::printf("    aggs %s\n", label);
    // Each aggregate is sequenced before `n` is read (argument evaluation
    // order is unspecified).
    size_t n = 777;
    auto r = c.min(&n);
    dc_opt("min", r, n);
    n = 777;
    r = c.max(&n);
    dc_opt("max", r, n);
    n = 777;
    r = c.sum(&n);
    dc_opt("sum", r, n);
    n = 777;
    r = c.avg(&n);
    dc_opt("avg", r, n);
    dc_opt("min-nondx", c.min(), 0);
}

static void dc_idx(const char* label, const std::vector<size_t>& v)
{
    std::printf("    %s:", label);
    for (auto i : v)
        std::printf(" %zu", i);
    std::printf("\n");
}

static void dc_sorts(const char* label, const realm::Dictionary& d)
{
    std::printf("    sorts %s\n", label);
    std::vector<size_t> v;
    d.sort(v, true);
    dc_idx("sort asc", v);
    d.sort(v, false);
    dc_idx("sort desc", v);
    v.clear();
    d.distinct(v);
    dc_idx("distinct", v);
    v = {3, 1};
    d.distinct(v, true);
    dc_idx("distinct asc (prefilled)", v);
    v.clear();
    d.distinct(v, false);
    dc_idx("distinct desc", v);
    v.clear();
    d.sort_keys(v, true);
    dc_idx("sort_keys asc", v);
    d.sort_keys(v, false);
    dc_idx("sort_keys desc", v);
    v.clear();
    d.distinct_keys(v);
    dc_idx("distinct_keys", v);
    v.clear();
    d.distinct_keys(v, false);
    dc_idx("distinct_keys desc", v);
}

static void dict_child()
{
    using namespace realm;
    mallopt(M_PERTURB, 0x5a);
    g_gr_dir = "/nonexistent";
    Group g;
    TableKey ka, kb, ke;
    ColKey cdm, cdi, cdd, cdt, cdc, cdl, cde, cm, cdik, cds;
    ObjKey oa;
    gr_try("schema", [&] {
        auto b = g.add_table("class_B");
        kb = b->get_key();
        b->add_column(type_Int, "x");
        auto e = g.add_table("class_E", Table::Type::Embedded);
        ke = e->get_key();
        e->add_column(type_Int, "y");
        auto a = g.add_table("class_A");
        ka = a->get_key();
        cdm = a->add_column_dictionary(type_Mixed, "dm", true);
        cdi = a->add_column_dictionary(type_Int, "di", true);
        cdd = a->add_column_dictionary(type_Double, "dd", false);
        cdt = a->add_column_dictionary(type_Timestamp, "dt", true);
        cdc = a->add_column_dictionary(type_Decimal, "dc", true);
        cds = a->add_column_dictionary(type_String, "ds", true);
        cdl = a->add_column_dictionary(*b, "dl");
        cde = a->add_column_dictionary(*e, "de");
        cm = a->add_column(type_Mixed, "m", true);
        cdik = a->add_column_dictionary(type_Int, "dik", false, type_Int);
        for (int i = 0; i < 20; ++i)
            b->create_object().set("x", int64_t(i));
        oa = a->create_object(ObjKey(5)).get_key();
        a->create_object(ObjKey(9));
        ct_mem(g);
    });
    gr_try("mixed insert/overwrite", [&] {
        auto a = g.get_table(ka);
        auto b = g.get_table(kb);
        auto d = a->get_object(oa).get_dictionary(cdm);
        std::printf("    key type %d value type %d\n", int(d.get_key_data_type()), int(d.get_value_data_type()));
        for (int i = 0; i < 120; ++i) {
            std::string k = "k" + std::to_string((i * 37) % 120);
            Mixed v;
            switch (i % 7) {
                case 0: v = Mixed(int64_t(i * 1000003)); break;
                case 1: v = Mixed(StringData(i % 2 ? "odd" : "even")); break;
                case 2: v = Mixed(double(i) / 3); break;
                case 3: v = Mixed(); break;
                case 4: v = Mixed(ObjLink(kb, b->get_object(size_t(i % 20)).get_key())); break;
                case 5: v = Mixed(Timestamp(i, i)); break;
                default: v = Mixed(Decimal128(i)); break;
            }
            auto r = d.insert(k, v);
            if (i % 30 == 0)
                std::printf("    insert %s new %d at %zu\n", k.c_str(), int(r.second), r.first.index());
        }
        auto r = d.insert("k3", Mixed(int64_t(42)));
        std::printf("    overwrite new %d at %zu\n", int(r.second), r.first.index());
        r = d.insert("k3", Mixed(int64_t(42)));
        std::printf("    same value new %d at %zu\n", int(r.second), r.first.index());
        r = d.insert("k4", b->get_object(3));
        std::printf("    insert obj new %d at %zu\n", int(r.second), r.first.index());
        dc_dump("dm", d);
        ct_mem(g);
    });
    gr_try("mixed lookups", [&] {
        auto a = g.get_table(ka);
        auto d = a->get_object(oa).get_dictionary(cdm);
        std::printf("    get k10 %s\n", dc_str(d.get("k10")).c_str());
        auto t = d.try_get("k11");
        std::printf("    try_get k11 %s\n", t ? dc_str(*t).c_str() : "none");
        t = d.try_get("nope");
        std::printf("    try_get nope %s\n", t ? dc_str(*t).c_str() : "none");
        std::printf("    contains k12 %d nope %d\n", int(d.contains("k12")), int(d.contains("nope")));
        auto it = d.find("k13");
        std::printf("    find k13 %zu end %d\n", it.index(), int(it == d.end()));
        it = d.find("zz");
        std::printf("    find zz end %d\n", int(it == d.end()));
        std::printf("    find_any 42 %zu\n", d.find_any(Mixed(int64_t(42))));
        std::printf("    find_any odd %zu\n", d.find_any(Mixed("odd")));
        std::printf("    find_any missing %zu\n", d.find_any(Mixed(int64_t(-5))));
        std::printf("    find_any_key k14 %zu\n", d.find_any_key(Mixed("k14")));
        std::printf("    find_any_key int %zu\n", d.find_any_key(Mixed(int64_t(1))));
        std::printf("    find_first odd %zu\n", d.find_first(Mixed("odd")));
        std::printf("    get_key 7 %s any 7 %s null 7 %d\n", dc_str(d.get_key(7)).c_str(), dc_str(d.get_any(7)).c_str(),
                    int(d.is_null(7)));
        size_t nulls = 0;
        for (size_t i = 0; i < d.size(); ++i)
            nulls += d.is_null(i);
        std::printf("    nulls %zu\n", nulls);
        size_t n = 0;
        for (auto i = d.begin(); i != d.end(); ++i)
            ++n;
        std::printf("    iterated %zu\n", n);
        auto obj = d.get_object("k4");
        std::printf("    get_object k4 %lld\n", (long long)(obj ? obj.get<int64_t>("x") : -1));
        dc_aggs("dm", d);
        dc_sorts("dm", d);
    });
    gr_try("get missing", [&] { g.get_table(ka)->get_object(oa).get_dictionary(cdm).get("missing"); });
    gr_try("get_any oob", [&] { g.get_table(ka)->get_object(oa).get_dictionary(cdm).get_any(100000); });
    gr_try("erase missing", [&] { g.get_table(ka)->get_object(oa).get_dictionary(cdm).erase("missing"); });
    gr_try("bad key $", [&] { g.get_table(ka)->get_object(oa).get_dictionary(cdm).insert("$x", 1); });
    gr_try("bad key dot", [&] { g.get_table(ka)->get_object(oa).get_dictionary(cdm).insert("a.b", 1); });
    gr_try("bad key type", [&] { g.get_table(ka)->get_object(oa).get_dictionary(cdm).insert(int64_t(5), 1); });
    gr_try("bad value type", [&] { g.get_table(ka)->get_object(oa).get_dictionary(cdi).insert("a", "str"); });
    gr_try("null into non-nullable", [&] { g.get_table(ka)->get_object(oa).get_dictionary(cdd).insert("a", Mixed()); });
    gr_try("int keys", [&] {
        auto d = g.get_table(ka)->get_object(oa).get_dictionary(cdik);
        for (int i = 0; i < 30; ++i)
            d.insert(int64_t((i * 7) % 30 - 10), int64_t(i));
        dc_dump("dik", d);
        std::printf("    get -3 %s\n", dc_str(d.get(int64_t(-3))).c_str());
        d.erase(int64_t(-3));
        std::printf("    try_erase 4 %d -3 %d\n", int(d.try_erase(int64_t(4))), int(d.try_erase(int64_t(-3))));
        dc_sorts("dik", d);
        ct_mem(g);
    });
    gr_try("erase", [&] {
        auto a = g.get_table(ka);
        auto d = a->get_object(oa).get_dictionary(cdm);
        d.erase("k20");
        std::printf("    try_erase k21 %d k20 %d\n", int(d.try_erase("k21")), int(d.try_erase("k20")));
        auto it = d.find("k22");
        it = d.erase(it);
        std::printf("    erase(it) -> %zu end %d\n", it.index(), int(it == d.end()));
        for (int i = 30; i < 90; i += 3)
            d.erase("k" + std::to_string(i));
        dc_dump("dm", d);
        ct_mem(g);
    });
    gr_try("typed aggregates", [&] {
        auto o = g.get_table(ka)->get_object(oa);
        auto di = o.get_dictionary(cdi);
        auto dd = o.get_dictionary(cdd);
        auto dt = o.get_dictionary(cdt);
        auto dc = o.get_dictionary(cdc);
        auto ds = o.get_dictionary(cds);
        dc_aggs("di empty", di);
        for (int i = 0; i < 40; ++i) {
            std::string k = "k" + std::to_string((i * 13) % 40);
            if (i % 9 == 4)
                di.insert(k, Mixed());
            else
                di.insert(k, int64_t((i * 2654435761u) % 1000) - 500);
            dd.insert(k, i % 11 == 3 ? std::numeric_limits<double>::quiet_NaN() : double(i) * 1.25 - 10);
            if (i % 5)
                dt.insert(k, Timestamp(1000 - i * 7, i));
            else
                dt.insert(k, Mixed());
            dc.insert(k, i % 6 == 1 ? Mixed() : Mixed(Decimal128(std::to_string(i) + ".25")));
            ds.insert(k, i % 4 ? Mixed(StringData(std::string(size_t(i % 5), char('a' + i % 3)))) : Mixed());
        }
        di.insert("big1", std::numeric_limits<int64_t>::max());
        di.insert("big2", int64_t(10));
        dc_aggs("di", di);
        dc_aggs("dd", dd);
        dc_aggs("dt", dt);
        dc_aggs("dc", dc);
        dc_sorts("di", di);
        dc_sorts("dd", dd);
        dc_sorts("ds", ds);
        ct_mem(g);
    });
    gr_try("aggregate on strings", [&] {
        auto ds = g.get_table(ka)->get_object(oa).get_dictionary(cds);
        dc_aggs("ds", ds);
    });
    gr_try("nested", [&] {
        auto o = g.get_table(ka)->get_object(oa);
        o.set_collection(cm, CollectionType::Dictionary);
        auto top = o.get_dictionary_ptr(cm);
        top->insert("a", 1);
        top->insert_collection("list", CollectionType::List);
        top->insert_collection("dict", CollectionType::Dictionary);
        auto l = top->get_list("list");
        for (int i = 0; i < 10; ++i)
            l->add(Mixed(int64_t(i * i)));
        l->insert_collection(3, CollectionType::Dictionary);
        l->get_dictionary(3)->insert("deep", "yes");
        auto sub = top->get_dictionary("dict");
        sub->insert("x", 1.5);
        sub->insert_collection("inner", CollectionType::List);
        sub->get_list("inner")->add(Mixed("s"));
        sub->insert_collection("inner2", CollectionType::Dictionary);
        sub->get_dictionary("inner2")->insert("q", Mixed(ObjLink(kb, g.get_table(kb)->get_object(7).get_key())));
        dc_dump("top", *top);
        dc_dump("sub", *sub);
        std::ostringstream js;
        o.to_json(js);
        std::printf("    json %zu fnv %016llx\n", js.str().size(),
                    (unsigned long long)gr_bytes_fnv(js.str().data(), js.str().size()));
        Path p;
        sub->get_dictionary("inner2")->get_path().path_from_top.size();
        auto sp = sub->get_dictionary("inner2")->get_short_path();
        std::printf("    short path %zu\n", sp.size());
        auto stable = sub->get_dictionary("inner2")->get_stable_path();
        std::printf("    stable path %zu\n", stable.size());
        // Replace a nested collection with a scalar, then erase one.
        top->insert("list", int64_t(9));
        top->erase("dict");
        dc_dump("top after", *top);
        // A nested collection re-created under the same key.
        top->insert_collection("dict", CollectionType::List);
        top->get_list("dict")->add(Mixed(int64_t(1)));
        top->insert_collection("dict", CollectionType::List);
        std::printf("    re-insert size %zu\n", top->get_list("dict")->size());
        ct_mem(g);
    });
    gr_try("nested get_list on scalar", [&] {
        g.get_table(ka)->get_object(oa).get_dictionary_ptr(cm)->get_list("a");
    });
    gr_try("nested get_dictionary missing", [&] {
        g.get_table(ka)->get_object(oa).get_dictionary_ptr(cm)->get_dictionary("zzz");
    });
    gr_try("nested on typed", [&] {
        g.get_table(ka)->get_object(oa).get_dictionary(cdi).insert_collection("x", CollectionType::List);
    });
    gr_try("links", [&] {
        auto a = g.get_table(ka);
        auto b = g.get_table(kb);
        auto o = a->get_object(oa);
        auto dl = o.get_dictionary(cdl);
        for (int i = 0; i < 12; ++i)
            dl.insert("l" + std::to_string(i), b->get_object(size_t(i)).get_key());
        dl.insert("lnull", Mixed());
        dl.insert("l3", b->get_object(size_t(15)).get_key());
        dc_dump("dl", dl);
        std::printf("    b0 backlinks %zu\n", b->get_object(0).get_backlink_count());
        auto lc = o.get_linkcollection_ptr(cdl);
        std::printf("    dlv size %zu target %s\n", lc->size(), std::string(lc->get_target_table()->get_name()).c_str());
        for (size_t i = 0; i < lc->size(); ++i) {
            auto k = lc->get_key(i);
            std::printf("    dlv %zu key %lld", i, (long long)k.value);
            if (k)
                std::printf(" x %lld", (long long)lc->get_object(i).get<int64_t>("x"));
            std::printf("\n");
        }
        auto cb = o.get_collection_ptr(cdl);
        std::printf("    cb size %zu null0 %d any1 %s\n", cb->size(), int(cb->is_null(0)), dc_str(cb->get_any(1)).c_str());
        auto clone = lc->clone_obj_list();
        std::printf("    clone size %zu owner %lld col match %d\n", clone->size(),
                    (long long)clone->get_owning_obj().get_key().value, int(clone->get_owning_col_key() == cdl));
        // Removing targets nullifies; invalidating leaves a tombstone link.
        b->remove_object(b->get_object(size_t(2)).get_key());
        b->get_object(size_t(4)).invalidate();
        dc_dump("dl after remove", o.get_dictionary(cdl));
        std::printf("    dlv size %zu\n", lc->size());
        // Mixed links nullified too.
        b->remove_object(b->get_object(size_t(5)).get_key());
        size_t links = 0;
        auto dm = o.get_dictionary(cdm);
        for (size_t i = 0; i < dm.size(); ++i)
            links += dm.get_any(i).is_type(type_TypedLink);
        std::printf("    dm links %zu\n", links);
        dl.erase("l6");
        dl.insert("l7", Mixed());
        ct_mem(g);
    });
    gr_try("embedded", [&] {
        auto o = g.get_table(ka)->get_object(oa);
        auto de = o.get_dictionary(cde);
        for (int i = 0; i < 6; ++i)
            de.create_and_insert_linked_object("e" + std::to_string(i)).set("y", int64_t(i * 11));
        de.create_and_insert_linked_object("e2").set("y", int64_t(-1));
        std::printf("    embedded rows %zu\n", g.get_table(ke)->size());
        de.erase("e4");
        std::printf("    embedded rows %zu\n", g.get_table(ke)->size());
        dc_dump("de", de);
        ct_mem(g);
    });
    gr_try("embedded insert obj", [&] {
        auto o = g.get_table(ka)->get_object(oa);
        o.get_dictionary(cde).insert("bad", g.get_table(ke)->get_object(0));
    });
    gr_try("copy/assign/clone", [&] {
        auto a = g.get_table(ka);
        auto o = a->get_object(oa);
        auto o2 = a->get_object(ObjKey(9));
        Dictionary d1 = o.get_dictionary(cdi);
        Dictionary d2(d1);
        Dictionary d3 = o2.get_dictionary(cdi);
        d3.insert("other", 1);
        d3 = d2;
        std::printf("    d3 size %zu col %d\n", d3.size(), int(d3.get_col_key() == cdi));
        auto c = o.get_collection_ptr(cdi)->clone_collection();
        std::printf("    clone size %zu\n", c->size());
        auto e = Dictionary();
        std::printf("    default attached %d\n", int(e.is_attached()));
        auto d4 = o2.get_dictionary(cdi);
        d4.clear();
        d1.clear();
        std::printf("    cleared %zu %zu\n", d4.size(), o.get_dictionary(cdi).size());
        auto dm = o.get_dictionary(cdm);
        dm.clear();
        auto dl = o.get_dictionary(cdl);
        dl.clear();
        std::printf("    b0 backlinks %zu\n", g.get_table(kb)->get_object(0).get_backlink_count());
        o.get_dictionary(cde).clear();
        std::printf("    embedded rows %zu\n", g.get_table(ke)->size());
        ct_mem(g);
    });
    gr_try("remove owner", [&] {
        auto a = g.get_table(ka);
        auto o = a->get_object(oa);
        auto ds = o.get_dictionary(cds);
        auto de = o.get_dictionary(cde);
        de.create_and_insert_linked_object("z").set("y", int64_t(5));
        o.get_dictionary(cdl).insert("q", g.get_table(kb)->get_object(0).get_key());
        o.remove();
        std::printf("    rows %zu embedded %zu\n", a->size(), g.get_table(ke)->size());
        std::printf("    stale attached %d\n", int(ds.is_attached()));
        ct_mem(g);
    });
    gr_try("stale accessor", [&] {
        auto a = g.get_table(ka);
        auto o = a->create_object(ObjKey(77));
        auto d = o.get_dictionary(cdi);
        d.insert("a", 1);
        o.remove();
        d.insert("b", 2);
    });
    std::fflush(stdout);
}

void dictionary_checks()
{
    std::printf("dictionary:\n");
    std::fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) {
        check(false, "dictionary fork");
        return;
    }
    if (pid == 0) {
        if (personality(ADDR_NO_RANDOMIZE) == -1)
            _exit(126);
        setenv("RDICT_CHILD", "1", 1);
        setenv("GLIBC_TUNABLES", "glibc.malloc.tcache_count=0", 1);
        execl("/proc/self/exe", "unwind_probe", static_cast<char*>(nullptr));
        _exit(127);
    }
    int st = 0;
    pid_t w;
    do {
        w = waitpid(pid, &st, 0);
    } while (w < 0 && errno == EINTR);
    check(w == pid && WIFEXITED(st) && WEXITSTATUS(st) == 0, "dictionary child");
}

// db.cpp: open/close/compact/write_copy/upgrade, the error paths a caller can
// reach, and the async commit helper. Paths are printed relative to the
// probe's temporary directory; durations are masked.
namespace {
std::string g_db_dir;
std::string db_mask(std::string m)
{
    for (size_t p; !g_db_dir.empty() && (p = m.find(g_db_dir)) != std::string::npos;)
        m.replace(p, g_db_dir.size(), "<dir>");
    auto t = m.find(" Thread ");
    if (m.rfind("DB: ", 0) == 0 && t != std::string::npos) {
        auto c = m.find(": ", t);
        if (c != std::string::npos)
            m = "DB: " + m.substr(c + 2);
    }
    // Durations, and a Transaction's log id (derived from its address).
    auto mask_number_after = [&m](const std::string& key) {
        auto k = m.find(key);
        if (k == std::string::npos)
            return;
        auto b = k + key.size(), e = b;
        while (e < m.size() && std::isdigit((unsigned char)m[e]))
            ++e;
        if (e > b)
            m.replace(b, e - b, "N");
    };
    mask_number_after(" in ");
    mask_number_after("Start write ");
    mask_number_after("Start read ");
    mask_number_after("End transaction ");
    return m;
}
struct DbProbeLogger : realm::util::Logger {
    void do_log(const realm::util::LogCategory& cat, Level level, const std::string& msg) override
    {
        if (cat.get_name() == "Realm.Storage.Object")
            return;
        std::printf("    log %s %d %s\n", cat.get_name().c_str(), int(level), db_mask(msg).c_str());
    }
};
template <class F>
void db_report(const char* what, F&& f)
{
    try {
        f();
        std::printf("  %s: no exception\n", what);
    }
    catch (const realm::Exception& e) {
        std::printf("  %s: %s code=%d what=\"%s\"\n", what, typeid(e).name(), int(e.code()),
                    db_mask(e.what()).c_str());
    }
    catch (const std::exception& e) {
        std::printf("  %s: %s what=\"%s\"\n", what, typeid(e).name(), db_mask(e.what()).c_str());
    }
}
void db_rm(const std::string& path)
{
    realm::DB::delete_files(path, nullptr, true);
}
size_t db_rows(const realm::DBRef& db)
{
    auto tr = db->start_read();
    auto t = tr->get_table("class_T");
    return t ? t->size() : size_t(-1);
}
void db_fill(const realm::DBRef& db, int n)
{
    auto tr = db->start_write();
    auto t = tr->get_table("class_T");
    if (!t) {
        t = tr->add_table("class_T");
        t->add_column(realm::type_Int, "v");
        t->add_column(realm::type_String, "s");
    }
    auto ck = t->get_column_key("v");
    auto sk = t->get_column_key("s");
    for (int i = 0; i < n; ++i)
        t->create_object().set(ck, int64_t(i) * 7919).set(sk, std::string(size_t(i % 40), 'x'));
    tr->commit();
}
} // namespace

void db_checks()
{
    using namespace realm;
    std::printf("db:\n");
    char tmpl[] = "/tmp/unwind_dbXXXXXX";
    g_db_dir = mkdtemp(tmpl);
    const std::string dir = g_db_dir;
    auto logger = std::make_shared<DbProbeLogger>();
    logger->set_level_threshold(util::Logger::Level::all);

    // Normal life cycle with every log line.
    std::string a = dir + "/a.realm";
    {
        DBOptions o;
        o.logger = logger;
        auto db = DB::create(make_in_realm_history(), a, o);
        db_fill(db, 300);
        auto tr = db->start_write();
        tr->get_table("class_T")->clear();
        tr->commit();
        db_fill(db, 20);
        std::printf("  versions %llu rows %zu\n", (unsigned long long)db->get_number_of_versions(), db_rows(db));
        std::printf("  compact: %d\n", int(db->compact()));
        std::printf("  compact bump: %d rows %zu\n", int(db->compact(true)), db_rows(db));
        db->write_copy(dir + "/copy.realm", nullptr);
        db_report("write_copy over existing", [&] { db->write_copy(dir + "/copy.realm", nullptr); });
        {
            auto db2 = DB::create(make_in_realm_history(), a);
            std::printf("  compact with 2 sessions: %d\n", int(db->compact()));
            db_report("second session, other durability", [&] {
                DBOptions m;
                m.durability = DBOptions::Durability::MemOnly;
                DB::create(make_in_realm_history(), a, m);
            });
            db_report("second session, no history", [&] { DB::create(a); });
        }
        db_report("start_read bad version", [&] { db->start_read(VersionID(9999, 0)); });
        db_report("close with open read", [&] {
            auto r = db->start_read();
            db->close();
        });
        db_report("claim_sync_agent twice", [&] {
            db->claim_sync_agent();
            db->claim_sync_agent();
        });
        db->release_sync_agent();
        db->close();
        std::printf("  closed: attached %d\n", int(db->is_attached()));
    }
    db_report("reopen without history", [&] { DB::create(a); });
    {
        auto db = DB::create(make_in_realm_history(), dir + "/copy.realm");
        std::printf("  copy rows %zu\n", db_rows(db));
    }
    db_report("immutable missing", [&] {
        DBOptions o;
        o.is_immutable = true;
        DB::create(dir + "/missing.realm", o);
    });
    db_report("no_create missing", [&] {
        DBOptions o;
        o.no_create = true;
        DB::create(make_in_realm_history(), dir + "/missing.realm", o);
    });
    {
        DBOptions o;
        o.is_immutable = true;
        auto db = DB::create(a, o);
        std::printf("  immutable rows %zu frozen %d\n", db_rows(db), int(db->start_frozen()->is_frozen()));
    }
    std::printf("  needs_upgrade missing %d current %d\n",
                int(DB::needs_file_format_upgrade(dir + "/missing.realm", {})),
                int(DB::needs_file_format_upgrade(a, {})));
    {
        std::ofstream(dir + "/junk.realm") << std::string(4096, 'j');
        db_report("needs_upgrade junk", [&] { DB::needs_file_format_upgrade(dir + "/junk.realm", {}); });
        db_report("open junk", [&] { DB::create(make_in_realm_history(), dir + "/junk.realm"); });
    }

    // Legacy files: refused upgrade, accepted upgrade (with callback and
    // backup), unsupported versions.
    for (const char* name : {"test_upgrade_database_4_22.realm", "test_upgrade_database_11.realm",
                             "test_upgrade_database_1000_1.realm", "test_upgrade_database_1000_23.realm"}) {
        std::string src = std::string("migration/corpus/") + name;
        if (!util::File::exists(src)) {
            std::printf("  %s: not in corpus\n", name);
            continue;
        }
        std::string p = dir + "/" + name;
        util::File::copy(src, p);
        std::printf("  %s: needs_upgrade %d\n", name, int(DB::needs_file_format_upgrade(p, {})));
        db_report("  no upgrade allowed", [&] {
            DBOptions o;
            o.allow_file_format_upgrade = false;
            DB::create(make_in_realm_history(), p, o);
        });
        db_report("  upgrade", [&] {
            DBOptions o;
            o.logger = logger;
            o.upgrade_callback = [](int from, int to) {
                std::printf("    upgrade_callback %d -> %d\n", from, to);
            };
            auto db = DB::create(make_in_realm_history(), p, o);
            std::printf("    after upgrade: needs_upgrade %d\n", int(DB::needs_file_format_upgrade(p, {})));
        });
        db_rm(p);
    }

    // In memory, and from a buffer.
    {
        DBOptions o;
        o.logger = logger;
        auto db = DB::create_in_memory(make_in_realm_history(), dir + "/mem.realm", o);
        db_fill(db, 50);
        std::printf("  in-memory rows %zu file exists %d\n", db_rows(db), int(util::File::exists(dir + "/mem.realm")));
        db_report("in-memory compact", [&] { std::printf("    compact %d\n", int(db->compact())); });
        auto tr = db->start_read();
        auto buf = tr->write_to_mem();
        tr->end_read();
        auto db2 = DB::create(BinaryData(buf.data(), buf.size()), false);
        std::printf("  buffer rows %zu\n", db_rows(db2));
        db2->close();
        auto copy = std::make_unique<char[]>(buf.size());
        std::memcpy(copy.get(), buf.data(), buf.size());
        auto db3 = DB::create(BinaryData(copy.release(), buf.size()), true);
        std::printf("  owned buffer rows %zu\n", db_rows(db3));
    }

    // Async writes: the commit helper thread.
    {
        DBOptions o;
        o.enable_async_writes = true;
        auto db = DB::create(make_in_realm_history(), dir + "/async.realm", o);
        db_fill(db, 10);
        auto tr = db->start_write();
        tr->get_table("class_T")->create_object();
        tr->promote_to_async();
        tr->commit_and_continue_writing();
        std::atomic<bool> synced{false};
        tr->async_complete_writes([&] { synced = true; });
        tr->prepare_for_close();
        tr->close();
        std::printf("  async synced %d rows %zu\n", int(synced.load()), db_rows(db));
    }

    // call_with_lock and the core file names.
    {
        std::string c = dir + "/cwl.realm";
        bool called = DB::call_with_lock(c, [&](const std::string& path) {
            std::printf("  call_with_lock callback %s\n", db_mask(path).c_str());
        });
        std::printf("  call_with_lock %d\n", int(called));
        for (auto t : {DB::CoreFileType::Lock, DB::CoreFileType::Storage, DB::CoreFileType::Management,
                       DB::CoreFileType::Note, DB::CoreFileType::Log})
            std::printf("  core file %s\n", db_mask(DB::get_core_file(c, t)).c_str());
        bool did = false;
        DB::delete_files(a, &did, true);
        std::printf("  delete_files did %d exists %d\n", int(did), int(util::File::exists(a)));
    }
    std::filesystem::remove_all(dir);
}

// transaction.cpp: stage errors, freeze/duplicate, import_copy_of for every
// accessor kind (allocation sequences included: several constructors are
// inlined into transaction.o) and replicate's schema errors.
void transaction_checks()
{
    using namespace realm;
    std::printf("transaction:\n");
    char tmpl[] = "/tmp/unwind_trXXXXXX";
    g_db_dir = mkdtemp(tmpl);
    const std::string dir = g_db_dir;
    auto db = DB::create(make_in_realm_history(), dir + "/t.realm");
    ColKey c_list, c_set, c_ilist, c_iset, c_dict, c_any, c_v;
    {
        auto tr = db->start_write();
        auto b = tr->add_table_with_primary_key("class_B", type_Int, "_id");
        c_v = b->add_column(type_Int, "v");
        auto a = tr->add_table_with_primary_key("class_A", type_Int, "_id");
        c_list = a->add_column_list(*b, "links");
        c_set = a->add_column_set(*b, "linkset");
        c_ilist = a->add_column_list(type_Int, "ints");
        c_iset = a->add_column_set(type_Int, "intset");
        c_dict = a->add_column_dictionary(type_Int, "dict");
        c_any = a->add_column(type_Mixed, "any", true);
        for (int i = 0; i < 5; ++i)
            b->create_object_with_primary_key(int64_t(i)).set(c_v, int64_t(i * 3));
        auto o = a->create_object_with_primary_key(int64_t(1));
        auto ll = o.get_linklist(c_list);
        auto ls = o.get_linkset(c_set);
        for (int i = 0; i < 5; ++i) {
            ll.add(b->get_objkey_from_primary_key(int64_t(4 - i)));
            ls.insert(b->get_objkey_from_primary_key(int64_t(i % 3)));
            o.get_list<int64_t>(c_ilist).add(i * 11);
            o.get_set<int64_t>(c_iset).insert(i * 5 % 7);
            o.get_dictionary(c_dict).insert(std::string("k") + std::to_string(i), int64_t(i));
        }
        o.set_collection(c_any, CollectionType::List);
        o.get_list_ptr<Mixed>(c_any)->add(Mixed(7));
        a->create_object_with_primary_key(int64_t(2));
        std::printf("  commit_and_continue_as_read: version>0 %d\n", int(tr->commit_and_continue_as_read().version > 0));
        std::printf("  stage after: %d\n", int(tr->get_transact_stage()));
        db_report("commit on reading", [&] { tr->commit(); });
        db_report("rollback on reading", [&] { tr->rollback(); });
        db_report("commit_and_continue_writing on reading", [&] { tr->commit_and_continue_writing(); });
        tr->promote_to_write();
        std::printf("  commit_size>0 %d\n", int(tr->get_commit_size() > 0));
        db_report("freeze while writing", [&] { tr->freeze(); });
        db_report("duplicate while writing", [&] { tr->duplicate(); });
        tr->get_table("class_B")->create_object_with_primary_key(int64_t(99));
        tr->commit_and_continue_writing();
        tr->rollback();
        std::printf("  stage after rollback: %d\n", int(tr->get_transact_stage()));
        db_report("end_read after rollback", [&] { tr->end_read(); });
    }
    auto src = db->start_read();
    auto a = src->get_table("class_A");
    auto b = src->get_table("class_B");
    auto o = a->get_object_with_primary_key(int64_t(1));
    auto o2 = a->get_object_with_primary_key(int64_t(2));
    {
        auto fr = src->freeze();
        std::printf("  frozen %d stage %d\n", int(fr->is_frozen()), int(fr->get_transact_stage()));
        auto d = fr->duplicate();
        std::printf("  duplicate of frozen: frozen %d\n", int(d->is_frozen()));
        auto d2 = src->duplicate();
        std::printf("  duplicate of read: frozen %d stage %d\n", int(d2->is_frozen()), int(d2->get_transact_stage()));
    }
    auto wr = db->start_write();
    auto report_obj = [](const char* what, const Obj& x) {
        std::printf("  %s: valid %d key %lld\n", what, int(x.is_valid()), (long long)x.get_key().value);
    };
    alloc_begin();
    auto io = wr->import_copy_of(o);
    alloc_end("import Obj");
    report_obj("import Obj", io);
    report_obj("import null Obj", wr->import_copy_of(Obj()));
    {
        auto t = wr->import_copy_of(ConstTableRef(a));
        std::printf("  import table: %s size %zu\n", t->get_name().data(), t->size());
    }
    alloc_begin();
    auto ill = wr->import_copy_of(o.get_linklist(c_list));
    alloc_end("import LnkLst");
    std::printf("  import LnkLst: size %zu first %lld\n", ill.size(), (long long)ill.get(0).value);
    {
        LnkLstPtr p = o.get_linklist_ptr(c_list);
        alloc_begin();
        auto ip = wr->import_copy_of(p);
        alloc_end("import LnkLstPtr");
        std::printf("  import LnkLstPtr: size %zu obj %lld\n", ip->size(), (long long)ip->get_object(1).get_key().value);
        LnkLstPtr np;
        std::printf("  import null LnkLstPtr: %d\n", int(wr->import_copy_of(np) == nullptr));
    }
    {
        LnkSetPtr p = o.get_linkset_ptr(c_set);
        alloc_begin();
        auto ip = wr->import_copy_of(p);
        alloc_end("import LnkSetPtr");
        std::printf("  import LnkSetPtr: size %zu\n", ip->size());
        LnkSetPtr np;
        std::printf("  import null LnkSetPtr: %d\n", int(wr->import_copy_of(np) == nullptr));
    }
    {
        LinkCollectionPtr p = o.get_linkcollection_ptr(c_list);
        alloc_begin();
        auto ip = wr->import_copy_of(p);
        alloc_end("import ObjList");
        std::printf("  import ObjList: size %zu\n", ip->size());
    }
    {
        auto lb = o.get_listbase_ptr(c_ilist);
        auto ip = wr->import_copy_of(*lb);
        std::printf("  import LstBase: size %zu v %s\n", ip->size(), std::to_string(ip->get_any(2).get_int()).c_str());
        auto sb = o.get_setbase_ptr(c_iset);
        auto is = wr->import_copy_of(*sb);
        std::printf("  import SetBase: size %zu\n", is->size());
        auto cb = o.get_collection_ptr(c_dict);
        auto ic = wr->import_copy_of(*cb);
        std::printf("  import CollectionBase: size %zu\n", ic->size());
        auto nested = o.get_list_ptr<Mixed>(c_any);
        auto in = wr->import_copy_of(*nested);
        std::printf("  import nested: size %zu\n", in->size());
    }
    {
        Query q = b->where().greater(c_v, int64_t(3));
        alloc_begin();
        auto iq = wr->import_copy_of(q, PayloadPolicy::Copy);
        alloc_end("import Query");
        std::printf("  import Query: count %zu\n", iq->count());
        auto tv = b->where().find_all();
        auto itv = wr->import_copy_of(tv, PayloadPolicy::Stay);
        std::printf("  import TableView: size %zu\n", itv->size());
    }
    // Objects deleted in the destination: every import falls back to its
    // empty form.
    wr->get_table("class_A")->get_object_with_primary_key(int64_t(1)).remove();
    report_obj("import deleted Obj", wr->import_copy_of(o));
    {
        alloc_begin();
        auto e1 = wr->import_copy_of(o.get_linklist(c_list));
        auto p1 = o.get_linklist_ptr(c_list);
        auto e2 = wr->import_copy_of(p1);
        auto s1 = o.get_linkset_ptr(c_set);
        auto e3 = wr->import_copy_of(s1);
        LinkCollectionPtr c1 = o.get_linkcollection_ptr(c_list);
        auto e4 = wr->import_copy_of(c1);
        alloc_end("import deleted collections");
        std::printf("  deleted: LnkLst %zu ptr %zu set %zu objlist %zu attached %d %d\n", e1.size(), e2->size(), e3->size(),
                    e4->size(), int(e1.is_attached()), int(e2->is_attached()));
        auto lb = o.get_listbase_ptr(c_ilist);
        auto sb = o.get_setbase_ptr(c_iset);
        auto cb = o.get_collection_ptr(c_dict);
        std::printf("  deleted: LstBase null %d SetBase null %d CollectionBase null %d\n",
                    int(wr->import_copy_of(*lb) == nullptr), int(wr->import_copy_of(*sb) == nullptr),
                    int(wr->import_copy_of(*cb) == nullptr));
    }
    report_obj("import second", wr->import_copy_of(o2));
    wr->rollback();
    db_report("import from ended", [&] { wr->import_copy_of(o); });

    // replicate's schema checks: a class without a primary key, a primary key
    // not named _id.
    for (const char* bad : {"nopk", "badpk"}) {
        auto db2 = DB::create(make_in_realm_history(), dir + "/" + bad + ".realm");
        {
            auto tr = db2->start_write();
            if (std::strcmp(bad, "nopk") == 0)
                tr->add_table("class_NoPk")->add_column(type_Int, "x");
            else
                tr->add_table_with_primary_key("class_BadPk", type_String, "id");
            tr->commit();
        }
        auto db3 = DB::create(make_in_realm_history(), dir + "/" + bad + "_copy.realm");
        auto rd = db2->start_read();
        auto dst = db3->start_write();
        db_report(bad, [&] { rd->copy_to(dst); });
    }
    // More than number_of_objects_to_create_before_committing objects: the
    // copy commits part way through the object loop.
    {
        auto db2 = DB::create(make_in_realm_history(), dir + "/many.realm");
        {
            auto tr = db2->start_write();
            auto t = tr->add_table_with_primary_key("class_M", type_Int, "_id");
            auto cv = t->add_column(type_Int, "v");
            for (int i = 0; i < 1005; ++i)
                t->create_object_with_primary_key(int64_t(i)).set(cv, int64_t(i) * 31);
            tr->commit();
        }
        auto db3 = DB::create(make_in_realm_history(), dir + "/many_copy.realm");
        auto rd = db2->start_read();
        auto dst = db3->start_write();
        auto before = db3->get_version_of_latest_snapshot();
        rd->copy_to(dst);
        dst->commit();
        auto after = db3->start_read();
        std::printf("  copy 1005: rows %zu commits %llu\n", after->get_table("class_M")->size(),
                    (unsigned long long)(after->get_version() - before));
    }
    std::filesystem::remove_all(dir);
}

#include <realm/list.hpp>
#include <realm/index_string.hpp>
#include <realm/query.hpp>

// --- index_string.cpp -------------------------------------------------------
//
// The traces reach the string index only through primary keys. These cover
// the rest: inner-node splits (> 1000 keys per node), long common prefixes
// (the 200-byte list fallback), the full-word length limit, the full-text
// and list-of-strings indexes, the case-insensitive and prefix searches.
// The index tree is hashed array by array (bytes and refs), so element
// widths, key order and allocation order all show.

static void ix_hash_tree(Fnv& h, realm::Allocator& alloc, realm::ref_type ref, size_t& arrays)
{
    // Content only: refs and the bytes past the payload vary from run to run
    // (they depend on what the earlier checks left in the file).
    using namespace realm;
    Array a(alloc);
    a.init_from_ref(ref);
    ++arrays;
    h.add(a.get_width());
    h.add(a.size());
    h.add(uint64_t(a.is_inner_bptree_node()) | uint64_t(a.has_refs()) << 1 | uint64_t(a.get_context_flag()) << 2);
    for (size_t i = 0; i < a.size(); ++i) {
        int64_t v = a.get(i);
        if (a.has_refs() && v != 0 && (v & 1) == 0)
            ix_hash_tree(h, alloc, ref_type(v), arrays);
        else
            h.add(uint64_t(v));
    }
}

static void ix_report_tree(const char* what, realm::Table& t, realm::ColKey col)
{
    auto* si = t.get_string_index(col);
    Fnv h;
    size_t arrays = 0;
    ix_hash_tree(h, t.get_alloc(), si->get_ref(), arrays);
    std::printf("  %s: arrays %zu fnv %016llx empty %d dups %d\n", what, arrays, (unsigned long long)h.h,
                int(si->is_empty()), int(si->has_duplicate_values()));
}

static void ix_print_keys(const char* what, const std::vector<realm::ObjKey>& v)
{
    Fnv h;
    for (auto k : v)
        h.add(uint64_t(k.value));
    std::printf("  %s: n %zu fnv %016llx", what, v.size(), (unsigned long long)h.h);
    for (size_t i = 0; i < v.size() && i < 6; ++i)
        std::printf(" %lld", (long long)v[i].value);
    std::printf("\n");
}

static uint32_t g_ix_rand = 12345;
static uint32_t ix_rand(uint32_t n)
{
    g_ix_rand = g_ix_rand * 1103515245u + 12345u;
    return (g_ix_rand >> 8) % n;
}

void index_checks()
{
    using namespace realm;
    std::printf("index_string:\n");
    char tmpl[] = "/tmp/unwind_ixXXXXXX";
    const std::string dir = mkdtemp(tmpl);
    auto db = DB::create(make_in_realm_history(), dir + "/i.realm");
    auto tr = db->start_write();
    auto t = tr->add_table_with_primary_key("class_I", type_Int, "_id");
    ColKey c_s = t->add_column(type_String, "s", true);
    ColKey c_f = t->add_column(type_String, "f", true);
    ColKey c_l = t->add_column_list(type_String, "l");
    ColKey c_m = t->add_column(type_Mixed, "m", true);
    ColKey c_i = t->add_column(type_Int, "i", true);
    t->add_search_index(c_s);
    t->add_fulltext_index(c_f);
    t->add_search_index(c_l);
    t->add_search_index(c_m);
    t->add_search_index(c_i);

    static const char* words[] = {"alpha", "Beta", "gamma", "delta", "épée", "Über", "zeta", "eta", "theta", "iota"};
    const std::string long_a(230, 'a');
    std::vector<ObjKey> keys;
    for (int i = 0; i < 2600; ++i) {
        auto o = t->create_object_with_primary_key(int64_t(i));
        keys.push_back(o.get_key());
        std::string s;
        switch (i % 7) {
            case 0: s = "k" + std::to_string(ix_rand(5000)); break;          // many distinct keys: splits
            case 1: s = words[i % 10]; break;                                // duplicates
            case 2: s = long_a + std::to_string(i % 13); break;              // > 200 byte common prefix
            case 3: s = std::string(1 + i % 9, char('A' + i % 26)); break;   // short, mixed case
            case 4: s = ""; break;
            case 5: s = std::string("pre") + char('a' + i % 26) + std::to_string(i); break;
            default: break;                                                  // null
        }
        if (i % 7 != 6)
            o.set(c_s, StringData(s));
        std::string text = std::string(words[i % 10]) + " " + words[(i * 3) % 10] + " w" + std::to_string(i % 37);
        o.set(c_f, StringData(text));
        auto l = o.get_list<String>(c_l);
        for (int j = 0; j < i % 4; ++j)
            l.add(StringData(words[(i + j * 7) % 10]));
        if (i % 3 == 0)
            l.add(StringData(words[i % 10])); // a duplicate inside one list
        if (i % 5 == 0)
            o.set(c_m, Mixed(int64_t(i % 11)));
        else if (i % 5 == 1)
            o.set(c_m, Mixed(StringData(words[i % 10])));
        o.set(c_i, int64_t((i * 7919) % 1500 - 700));
    }
    ix_report_tree("s after insert", *t, c_s);
    ix_report_tree("f after insert", *t, c_f);
    ix_report_tree("l after insert", *t, c_l);
    ix_report_tree("m after insert", *t, c_m);
    ix_report_tree("i after insert", *t, c_i);

    auto* si = t->get_string_index(c_s);
    std::printf("  count alpha %zu Beta %zu empty %zu null %zu long %zu\n", si->count(Mixed(StringData("alpha"))),
                si->count(Mixed(StringData("Beta"))), si->count(Mixed(StringData(""))), si->count(Mixed()),
                si->count(Mixed(StringData(long_a + "5"))));
    std::printf("  find_first alpha %lld missing %lld\n", (long long)si->find_first(Mixed(StringData("alpha"))).value,
                (long long)si->find_first(Mixed(StringData("nope"))).value);
    for (const char* q : {"alpha", "BETA", "ÉPÉE", "über", "aaaa", "", "k1"}) {
        std::vector<ObjKey> r1, r2;
        si->find_all(r1, Mixed(StringData(q)), false);
        si->find_all(r2, Mixed(StringData(q)), true);
        std::string label = std::string("find_all '") + q + "'";
        ix_print_keys(label.c_str(), r1);
        ix_print_keys((label + " [c]").c_str(), r2);
    }
    {
        std::vector<ObjKey> r;
        si->find_all(r, Mixed(StringData(long_a + "7")), true);
        ix_print_keys("find_all long [c]", r);
        InternalFindResult res;
        auto fr = si->find_all_no_copy(Mixed(StringData(long_a + "7")), res);
        std::printf("  no_copy long: %d %zu %zu\n", int(fr), res.start_ndx, res.end_ndx);
        fr = si->find_all_no_copy(Mixed(StringData("Beta")), res);
        std::printf("  no_copy Beta: %d %zu %zu\n", int(fr), res.start_ndx, res.end_ndx);
    }
    auto* fi = t->get_string_index(c_f);
    for (const char* q : {"alpha", "alpha beta", "gamma -delta", "w1*", "alpha -w3", "-alpha", "epee", "nothing here",
                          "alpha -beta -gamma"}) {
        std::vector<ObjKey> r;
        std::string label = std::string("fulltext '") + q + "'";
        db_report(label.c_str(), [&] {
            fi->find_all_fulltext(r, StringData(q));
        });
        ix_print_keys(label.c_str(), r);
    }
    db_report("fulltext empty", [&] {
        std::vector<ObjKey> r;
        fi->find_all_fulltext(r, StringData(""));
    });
    db_report("fulltext exclude prefix", [&] {
        std::vector<ObjKey> r;
        fi->find_all_fulltext(r, StringData("alpha -bet*"));
    });
    {
        auto q = t->where().equal(c_l, StringData("gamma"));
        std::printf("  list query gamma %zu\n", q.count());
        auto q2 = t->where().equal(c_m, Mixed(int64_t(3)));
        std::printf("  mixed query 3 %zu\n", q2.count());
        auto q3 = t->where().equal(c_i, int64_t(-700));
        std::printf("  int query -700 %zu\n", q3.count());
    }

    // set / erase through the object API
    for (int i = 0; i < 2600; i += 3) {
        auto o = t->get_object(keys[i]);
        if (i % 2)
            o.set(c_s, StringData(std::string("re") + std::to_string(i % 50)));
        else
            o.set_null(c_s);
        o.set(c_f, StringData(std::string(words[(i + 1) % 10]) + " new" + std::to_string(i % 5)));
        o.get_list<String>(c_l).clear();
        o.set(c_i, int64_t(i % 3));
    }
    ix_report_tree("s after set", *t, c_s);
    ix_report_tree("f after set", *t, c_f);
    ix_report_tree("l after set", *t, c_l);
    ix_report_tree("i after set", *t, c_i);
    for (int i = 0; i < 2600; i += 2)
        t->remove_object(keys[i]);
    ix_report_tree("s after erase", *t, c_s);
    ix_report_tree("f after erase", *t, c_f);
    ix_report_tree("l after erase", *t, c_l);
    ix_report_tree("m after erase", *t, c_m);

    // the full-word length limit (list-of-strings index)
    db_report("long list string", [&] {
        auto o = t->create_object_with_primary_key(int64_t(100000));
        o.get_list<String>(c_l).add(StringData(std::string(300, 'x')));
    });
    // build an index over existing data (insert_bulk / insert_bulk_list)
    t->remove_search_index(c_s);
    t->remove_search_index(c_l);
    t->add_search_index(c_s);
    t->add_search_index(c_l);
    ix_report_tree("s rebuilt", *t, c_s);
    ix_report_tree("l rebuilt", *t, c_l);
    t->clear();
    ix_report_tree("s cleared", *t, c_s);
    tr->commit();
}

// ---------------------------------------------------------------------------
// link_translator.cpp: LinkTranslator::run() builds the collection accessor
// for the origin column on its own stack (LnkLst / Lst<Mixed> / LnkSet /
// Set<Mixed> / Dictionary) or forwards the column for a plain link or mixed
// property; any other column type throws std::runtime_error. The translator
// below prints what it is handed, then edits through the accessor so a wrongly
// built accessor (owner, index, column, allocator) shows up as a different
// file or a crash.
// ---------------------------------------------------------------------------
#include <realm/link_translator.hpp>
#include <realm/set.hpp>
#include <realm/dictionary.hpp>

struct ProbeTranslator : realm::LinkTranslator {
    realm::ObjKey target;
    ProbeTranslator(realm::Obj o, realm::ColKey c, realm::ObjKey t)
        : LinkTranslator(o, c)
        , target(t)
    {
    }
    void on_list_of_links(realm::LnkLst& l) override
    {
        std::printf("    list_of_links size %zu col %lld obj %lld:", l.size(), (long long)l.get_col_key().value,
                    (long long)l.get_owner_key().value);
        for (size_t i = 0; i < l.size(); ++i)
            std::printf(" %lld", (long long)l.get(i).value);
        std::printf("\n");
        auto n = l.find_first(target);
        if (n != realm::npos)
            l.remove(n);
        l.add(target);
    }
    void on_list_of_mixed(realm::Lst<realm::Mixed>& l) override
    {
        std::printf("    list_of_mixed size %zu:", l.size());
        for (size_t i = 0; i < l.size(); ++i)
            std::printf(" %s", l.get(i).to_string(64).c_str());
        std::printf("\n");
        l.insert(0, realm::Mixed(int64_t(77)));
    }
    void on_set_of_links(realm::LnkSet& s) override
    {
        std::printf("    set_of_links size %zu:", s.size());
        for (size_t i = 0; i < s.size(); ++i)
            std::printf(" %lld", (long long)s.get(i).value);
        std::printf("\n");
        s.erase(target);
    }
    void on_set_of_mixed(realm::Set<realm::Mixed>& s) override
    {
        // Set<Mixed>::get is header-inline: call the out-of-line copy (which
        // link_translator.cpp.o is the first to emit) through a volatile
        // pointer-to-member so GCC cannot inline it.
        static realm::Mixed (realm::Set<realm::Mixed>::* volatile getp)(size_t) const = &realm::Set<realm::Mixed>::get;
        std::printf("    set_of_mixed size %zu:", s.size());
        for (size_t i = 0; i < s.size(); ++i)
            std::printf(" %s", (s.*getp)(i).to_string(64).c_str());
        std::printf("\n");
        try {
            (void)(s.*getp)(s.size() + 3);
        }
        catch (const std::exception& e) {
            std::printf("    Set<Mixed>::get past end: %s\n", e.what());
        }
        s.insert(realm::Mixed(int64_t(5)));
    }
    void on_dictionary(realm::Dictionary& d) override
    {
        std::printf("    dictionary size %zu\n", d.size());
        d.insert("added", realm::Mixed(target));
    }
    void on_link_property(realm::ColKey c) override
    {
        std::printf("    link_property col %lld value %lld\n", (long long)c.value,
                    (long long)m_origin_obj.get<realm::ObjKey>(c).value);
        m_origin_obj.set_null(c);
    }
    void on_mixed_property(realm::ColKey c) override
    {
        std::printf("    mixed_property col %lld value %s\n", (long long)c.value,
                    m_origin_obj.get<realm::Mixed>(c).to_string(64).c_str());
    }
};

void link_translator_checks()
{
    using namespace realm;
    std::printf("link_translator:\n");
    char tmpl[] = "/tmp/unwind_ltXXXXXX";
    const std::string dir = mkdtemp(tmpl);
    auto db = DB::create(make_in_realm_history(), dir + "/l.realm");
    auto tr = db->start_write();
    auto tt = tr->add_table("class_T");
    auto t = tr->add_table("class_O");
    ColKey c_link = t->add_column(*tt, "link");
    ColKey c_mixed = t->add_column(type_Mixed, "mixed", true);
    ColKey c_ll = t->add_column_list(*tt, "ll");
    ColKey c_lm = t->add_column_list(type_Mixed, "lm", true);
    ColKey c_sl = t->add_column_set(*tt, "sl");
    ColKey c_sm = t->add_column_set(type_Mixed, "sm", true);
    ColKey c_dl = t->add_column_dictionary(*tt, "dl");
    ColKey c_int = t->add_column(type_Int, "int");
    ColKey c_li = t->add_column_list(type_Int, "li");
    ColKey c_ss = t->add_column_set(type_String, "ss");
    ColKey c_str = t->add_column(type_String, "str");
    std::vector<ObjKey> tk;
    for (int i = 0; i < 6; ++i)
        tk.push_back(tt->create_object().get_key());
    for (int i = 0; i < 3; ++i) {
        auto o = t->create_object();
        o.set(c_link, tk[i]);
        o.set(c_mixed, Mixed(ObjLink(tt->get_key(), tk[i + 1])));
        auto ll = o.get_linklist(c_ll);
        for (int j = 0; j <= i + 1; ++j)
            ll.add(tk[j]);
        auto lm = o.get_list<Mixed>(c_lm);
        lm.add(Mixed(int64_t(i)));
        lm.add(Mixed(StringData("s")));
        lm.add(Mixed());
        auto sl = o.get_linkset(c_sl);
        for (int j = 0; j < 3; ++j)
            sl.insert(tk[(i + j) % 6]);
        auto sm = o.get_set<Mixed>(c_sm);
        sm.insert(Mixed(int64_t(i * 10)));
        sm.insert(Mixed(StringData("x")));
        auto dl = o.get_dictionary(c_dl);
        dl.insert("a", tk[i]);
    }
    for (ColKey c : {c_link, c_mixed, c_ll, c_lm, c_sl, c_sm, c_dl, c_int, c_li, c_ss, c_str}) {
        for (auto o : *t) {
            std::printf("  col %s obj %lld\n", t->get_column_name(c).data(), (long long)o.get_key().value);
            ProbeTranslator pt(o, c, tk[1]);
            alloc_begin();
            try {
                pt.run();
                alloc_end("run");
            }
            catch (const std::runtime_error& e) {
                alloc_end("run (threw)");
                std::printf("    runtime_error: %s\n", e.what());
            }
        }
    }
    tr->commit();
    auto rt = db->start_read();
    auto t2 = rt->get_table("class_O");
    for (auto o : *t2) {
        std::printf("  after obj %lld: link %lld ll %zu lm %zu sl %zu sm %zu dl %zu\n", (long long)o.get_key().value,
                    (long long)o.get<ObjKey>(c_link).value, o.get_linklist(c_ll).size(), o.get_list<Mixed>(c_lm).size(),
                    o.get_linkset(c_sl).size(), o.get_set<Mixed>(c_sm).size(), o.get_dictionary(c_dl).size());
    }
    rt.reset();
    tr.reset();
    db.reset();
    std::filesystem::remove_all(dir);
}

#include <realm/object_converter.hpp>

namespace {
struct OcCols {
    realm::TableRef s, p, n, e;
};

// The same schema in both Realms (column keys may differ; names match).
OcCols oc_schema(realm::Transaction& tr)
{
    using namespace realm;
    OcCols c;
    c.p = tr.add_table_with_primary_key("class_P", type_Int, "_id");
    c.p->add_column(type_Int, "v");
    c.n = tr.add_table("class_N");
    c.n->add_column(type_Int, "v");
    c.e = tr.add_table("class_E", Table::Type::Embedded);
    c.e->add_column(type_Int, "x");
    c.e->add_column_list(type_Mixed, "lm", true);
    c.s = tr.add_table_with_primary_key("class_S", type_Int, "_id");
    c.s->add_column(type_Int, "i");
    c.s->add_column(type_String, "s", true);
    c.s->add_column_list(type_Int, "li");
    c.s->add_column_set(type_String, "ss");
    c.s->add_column_dictionary(type_Int, "di");
    c.s->add_column(type_Mixed, "m", true);
    c.s->add_column_list(type_Mixed, "lm", true);
    c.s->add_column_dictionary(type_Mixed, "dm", true);
    c.s->add_column_set(type_Mixed, "sm", true);
    c.s->add_column(*c.p, "lp");
    c.s->add_column(*c.n, "ln");
    c.s->add_column_list(*c.p, "llp");
    c.s->add_column_list(*c.n, "lln");
    c.s->add_column_set(*c.n, "sln");
    c.s->add_column_dictionary(*c.p, "dlp");
    c.s->add_column(*c.e, "em");
    c.s->add_column_list(*c.e, "lem");
    c.s->add_column_dictionary(*c.e, "dem");
    return c;
}

void oc_fill(OcCols& c, realm::Obj o, int seed)
{
    using namespace realm;
    auto col = [&](const char* name) {
        return c.s->get_column_key(name);
    };
    std::vector<ObjKey> pk, nk;
    for (int i = 0; i < 4; ++i)
        pk.push_back(c.p->create_object_with_primary_key(int64_t(i + seed)).set("v", int64_t(i)).get_key());
    for (int i = 0; i < 3; ++i)
        nk.push_back(c.n->create_object().set("v", int64_t(i * seed)).get_key());
    o.set(col("i"), int64_t(seed * 3));
    o.set(col("s"), seed % 2 ? StringData("odd") : StringData());
    auto li = o.get_list<int64_t>(col("li"));
    for (int i = 0; i < 4 + seed % 3; ++i)
        li.add(int64_t(i * (i % 2 ? seed : 1)));
    auto ss = o.get_set<String>(col("ss"));
    ss.insert(seed % 2 ? "b" : "a");
    ss.insert("c");
    ss.insert(std::string(20 + seed, 'z'));
    auto di = o.get_dictionary(col("di"));
    di.insert("k1", int64_t(seed));
    di.insert(seed % 2 ? "k2" : "k3", int64_t(2));
    if (seed % 2) {
        o.set_collection(col("m"), CollectionType::List);
        auto ml = o.get_list<Mixed>(col("m"));
        ml.add(Mixed(int64_t(1)));
        ml.insert_collection(1, CollectionType::Dictionary);
        auto d = ml.get_dictionary(1);
        d->insert("deep", Mixed(StringData("v")));
        d->insert_collection("lst", CollectionType::List);
        d->get_list("lst")->add(Mixed(int64_t(seed)));
    }
    else {
        o.set(col("m"), Mixed(ObjLink(c.n->get_key(), nk[1])));
    }
    auto lm = o.get_list<Mixed>(col("lm"));
    lm.add(Mixed(int64_t(seed)));
    lm.add(Mixed(StringData("same")));
    lm.add(Mixed(ObjLink(c.p->get_key(), pk[seed % 4])));
    lm.insert_collection(3, seed % 2 ? CollectionType::List : CollectionType::Dictionary);
    if (seed % 2)
        lm.get_list(3)->add(Mixed(1.5));
    else
        lm.get_dictionary(3)->insert("q", Mixed(true));
    lm.add(Mixed(ObjLink(c.n->get_key(), nk[seed % 3])));
    lm.add(Mixed(int64_t(99)));
    auto dm = o.get_dictionary(col("dm"));
    dm.insert("a", Mixed(int64_t(seed)));
    dm.insert(seed % 2 ? "b" : "c", Mixed(StringData("x")));
    dm.insert_collection("n", seed % 2 ? CollectionType::Dictionary : CollectionType::List);
    if (seed % 2)
        dm.get_dictionary("n")->insert("z", Mixed(int64_t(seed)));
    else
        dm.get_list("n")->add(Mixed(int64_t(seed)));
    dm.insert("t", Mixed(ObjLink(c.p->get_key(), pk[1])));
    auto sm = o.get_set<Mixed>(col("sm"));
    sm.insert(Mixed(int64_t(seed % 3)));
    sm.insert(Mixed(StringData("m")));
    sm.insert(Mixed(ObjLink(c.p->get_key(), pk[2])));
    o.set(col("lp"), pk[seed % 4]);
    o.set(col("ln"), nk[seed % 3]);
    auto llp = o.get_linklist(col("llp"));
    for (int i = 0; i < 3; ++i)
        llp.add(pk[(i + seed) % 4]);
    auto lln = o.get_linklist(col("lln"));
    for (int i = 0; i < 2 + seed % 2; ++i)
        lln.add(nk[i % 3]);
    auto sln = o.get_linkset(col("sln"));
    sln.insert(nk[seed % 3]);
    sln.insert(nk[(seed + 1) % 3]);
    auto dlp = o.get_dictionary(col("dlp"));
    dlp.insert("p", pk[seed % 4]);
    if (seed % 2)
        dlp.insert("q", pk[3]);
    auto em = o.create_and_set_linked_object(col("em"));
    em.set("x", int64_t(seed));
    em.get_list<Mixed>("lm").add(Mixed(int64_t(seed)));
    auto lem = o.get_linklist(col("lem"));
    for (int i = 0; i < 1 + seed % 2; ++i)
        lem.create_and_insert_linked_object(i).set("x", int64_t(i + seed));
    auto dem = o.get_dictionary(col("dem"));
    dem.create_and_insert_linked_object("e").set("x", int64_t(seed * 7));
    // An unresolved link: the P object is turned into a tombstone.
    if (seed == 3)
        c.p->invalidate_object(pk[3]);
}

void oc_copy(const char* label, realm::ConstTableRef src_t, realm::TableRef dst_t, realm::Obj src, realm::Obj dst)
{
    using namespace realm;
    std::printf("  %s:\n", label);
    converters::EmbeddedObjectConverter ec;
    bool updated = false;
    alloc_begin();
    try {
        converters::InterRealmObjectConverter conv(src_t, dst_t, &ec);
        conv.copy(src, dst, &updated);
        ec.process_pending();
        alloc_end("    copy");
    }
    catch (const std::exception& e) {
        alloc_end("    copy (threw)");
        std::printf("    threw: %s\n", e.what());
    }
    std::printf("    updated %d\n    dst %s\n", int(updated), dst.to_string().c_str());
}
} // namespace

void object_converter_checks()
{
    using namespace realm;
    std::printf("object_converter:\n");
    char tmpl[] = "/tmp/unwind_ocXXXXXX";
    const std::string dir = mkdtemp(tmpl);
    auto db1 = DB::create(make_in_realm_history(), dir + "/src.realm");
    auto db2 = DB::create(make_in_realm_history(), dir + "/dst.realm");
    auto t1 = db1->start_write();
    auto t2 = db2->start_write();
    auto a = oc_schema(*t1);
    auto b = oc_schema(*t2);
    std::vector<Obj> src;
    for (int seed : {1, 2, 3})
        src.push_back(a.s->create_object_with_primary_key(int64_t(seed)));
    for (int i = 0; i < 3; ++i)
        oc_fill(a, src[i], i + 1);
    // dst P holds the same primary keys under different ObjKeys.
    for (int pk = 9; pk >= 0; --pk)
        b.p->create_object_with_primary_key(int64_t(pk));
    // dst: object 1 empty, object 2 filled differently, object 3 missing.
    auto d1 = b.s->create_object_with_primary_key(int64_t(1));
    auto d2 = b.s->create_object_with_primary_key(int64_t(2));
    oc_fill(b, d2, 5);
    auto d3 = b.s->create_object_with_primary_key(int64_t(3));
    oc_copy("cross-realm into empty", a.s, b.s, src[0], d1);
    oc_copy("cross-realm into different", a.s, b.s, src[1], d2);
    oc_copy("cross-realm with tombstone", a.s, b.s, src[2], d3);
    oc_copy("cross-realm again (no change)", a.s, b.s, src[1], d2);
    oc_copy("cross-realm shrink", a.s, b.s, src[0], d2);
    std::printf("  dst P %zu N %zu E %zu\n", b.p->size(), b.n->size(), b.e->size());
    // Same Realm: ObjKeys carry over.
    auto s4 = a.s->create_object_with_primary_key(int64_t(4));
    oc_copy("same-realm", a.s, a.s, src[1], s4);
    oc_copy("same-realm overwrite", a.s, a.s, src[2], s4);
    // A destination table without the link column: the converter constructor
    // fails while building its column cache.
    auto bad = t2->add_table_with_primary_key("class_Bad", type_Int, "_id");
    bad->add_column(type_Int, "i");
    oc_copy("missing column", a.s, bad, src[0], bad->create_object_with_primary_key(int64_t(1)));

    // Obj::handle_multiple_backlinks_during_schema_migration: a table linked
    // twice becomes embedded, so each extra backlink gets a copy.
    auto tt = t1->add_table("class_T");
    tt->add_column(type_Int, "v");
    tt->add_column_list(type_Mixed, "lm", true);
    auto to = t1->add_table("class_O");
    auto c_l = to->add_column(*tt, "l");
    auto c_ll = to->add_column_list(*tt, "ll");
    std::vector<ObjKey> tk;
    for (int i = 0; i < 3; ++i) {
        auto o = tt->create_object().set("v", int64_t(i + 10));
        o.get_list<Mixed>("lm").add(Mixed(int64_t(i)));
        tk.push_back(o.get_key());
    }
    for (int i = 0; i < 3; ++i) {
        auto o = to->create_object();
        o.set(c_l, tk[i % 2]);
        o.get_linklist(c_ll).add(tk[(i + 1) % 3]);
    }
    alloc_begin();
    try {
        tt->set_table_type(Table::Type::Embedded, true);
        alloc_end("  set_table_type(Embedded)");
    }
    catch (const std::exception& e) {
        alloc_end("  set_table_type (threw)");
        std::printf("    threw: %s\n", e.what());
    }
    std::printf("  T size %zu\n", tt->size());
    for (auto o : *to)
        std::printf("  O %s\n", o.to_string().c_str());
    t1->commit();
    t2->commit();
    t1.reset();
    t2.reset();
    db1.reset();
    db2.reset();
    std::filesystem::remove_all(dir);
}

// --- geospatial.cpp ---
// Diff-test never reaches geospatial.cpp, so every function and error text is
// exercised here: string forms, region conversion (each GeoJSON validation
// error), containment, GeoBox <-> polygon, and storage of GeoPoints in an
// embedded table, with the allocation sequence of each step.
// S2Polygon::Init keys a std::map by S2Loop*, so the order in which it frees
// its nodes follows heap addresses, which differ between the probe binaries.
// Region builds therefore print each run of consecutive frees sorted; the
// order of allocations, and of everything else, is still compared.
static void geo_alloc_end(const char* what)
{
    g_alloc_log = false;
    std::istringstream in(std::string(g_alloc_buf, g_alloc_len));
    std::vector<std::string> v{std::istream_iterator<std::string>(in), std::istream_iterator<std::string>()};
    for (size_t i = 0; i < v.size();) {
        size_t j = i;
        while (j < v.size() && v[j][0] == '-')
            ++j;
        std::sort(v.begin() + i, v.begin() + j);
        i = j == i ? i + 1 : j;
    }
    std::string r;
    for (auto& e : v)
        r += e + " ";
    std::printf("    allocs %s: %s\n", what, r.c_str());
}

static void geo_status(const char* what, const realm::Status& st)
{
    if (st.is_ok())
        std::printf("  %s: OK\n", what);
    else
        std::printf("  %s: %d %s\n", what, int(st.code()), st.reason().c_str());
}

static void geo_show(const char* what, const realm::Geospatial& g)
{
    using namespace realm;
    alloc_begin();
    std::string s = g.to_string();
    alloc_end("to_string");
    std::ostringstream os;
    os << g;
    std::string t = g.get_type_string();
    std::printf("  %s: type %d '%s' cap %zu '%s' os '%s'\n", what, int(g.get_type()), t.c_str(), s.capacity(),
                s.c_str(), os.str().c_str());
    alloc_begin();
    Status st = g.is_valid();
    geo_alloc_end("is_valid");
    geo_status("    is_valid", st);
    alloc_begin();
    GeoRegion r(g);
    Status st2 = r.get_conversion_status();
    geo_alloc_end("GeoRegion");
    geo_status("    region", st2);
    for (GeoPoint p : {GeoPoint{0.5, 0.5}, GeoPoint{5, 5}, GeoPoint{-0.5, 0.25, 7}, GeoPoint{10, 100}, GeoPoint{170, 10}}) {
        alloc_begin();
        bool c = g.contains(p);
        bool c2 = r.contains(std::optional<GeoPoint>(p));
        geo_alloc_end("contains");
        std::printf("    contains(%g,%g) %d %d\n", p.longitude, p.latitude, int(c), int(c2));
    }
    std::printf("    contains(nullopt) %d\n", int(r.contains(std::nullopt)));
}

static realm::GeoPolygon geo_ring(std::initializer_list<std::vector<realm::GeoPoint>> rings)
{
    return realm::GeoPolygon{std::vector<std::vector<realm::GeoPoint>>(rings)};
}

void geospatial_checks()
{
    using namespace realm;
    std::printf("geospatial:\n");
    using P = GeoPoint;
    geo_show("null", Geospatial{});
    geo_show("point", Geospatial{P{1.5, -2.25}});
    geo_show("point3", Geospatial{P{1.5, -2.25, 100.125}});
    geo_show("box", Geospatial{GeoBox{P{-1, -1}, P{2, 3}}});
    geo_show("box3", Geospatial{GeoBox{P{-1, -1, 5}, P{2, 3, 6}}});
    geo_show("box-oob", Geospatial{GeoBox{P{-1, -1}, P{200, 3}}});
    geo_show("polygon", Geospatial{geo_ring({{P{-2, -2}, P{3, -2}, P{3, 3}, P{-2, 3}, P{-2, -2}}})});
    geo_show("polygon-hole", Geospatial{geo_ring({{P{-4, -4}, P{4, -4}, P{4, 4}, P{-4, 4}, P{-4, -4}},
                                                  {P{0, 0}, P{1, 0}, P{1, 1}, P{0, 1}, P{0, 0}}})});
    geo_show("polygon-dups", Geospatial{geo_ring({{P{-2, -2}, P{-2, -2}, P{3, -2}, P{3, 3}, P{3, 3}, P{-2, 3}, P{-2, -2}}})});
    geo_show("polygon-3d", Geospatial{geo_ring({{P{-2, -2, 1}, P{3, -2}, P{3, 3, 2.5}, P{-2, 3}, P{-2, -2, 1}}})});
    geo_show("no-rings", Geospatial{GeoPolygon{std::vector<std::vector<GeoPoint>>{}}});
    geo_show("empty-ring", Geospatial{geo_ring({{}})});
    geo_show("oob", Geospatial{geo_ring({{P{-2, -2}, P{3, -2}, P{3, 93}, P{-2, -2}}})});
    geo_show("nan", Geospatial{geo_ring({{P{-2, -2}, P{std::nan(""), -2}, P{3, 3}, P{-2, -2}}})});
    geo_show("not-closed", Geospatial{geo_ring({{P{-2, -2}, P{3, -2}, P{3, 3}, P{-2, 3}}})});
    geo_show("not-closed-alt", Geospatial{geo_ring({{P{-2, -2, 1}, P{3, -2}, P{3, 3}, P{-2, -2, 2}}})});
    geo_show("two-vertices", Geospatial{geo_ring({{P{-2, -2}, P{3, -2}, P{3, -2}, P{-2, -2}}})});
    geo_show("bowtie", Geospatial{geo_ring({{P{0, 0}, P{2, 2}, P{2, 0}, P{0, 2}, P{0, 0}}})});
    geo_show("hole-outside", Geospatial{geo_ring({{P{-4, -4}, P{4, -4}, P{4, 4}, P{-4, 4}, P{-4, -4}},
                                                  {P{10, 10}, P{11, 10}, P{11, 11}, P{10, 11}, P{10, 10}}})});
    geo_show("hole-nested", Geospatial{geo_ring({{P{-8, -8}, P{8, -8}, P{8, 8}, P{-8, 8}, P{-8, -8}},
                                                 {P{-4, -4}, P{4, -4}, P{4, 4}, P{-4, 4}, P{-4, -4}},
                                                 {P{-1, -1}, P{1, -1}, P{1, 1}, P{-1, 1}, P{-1, -1}}})});
    geo_show("holes-overlap", Geospatial{geo_ring({{P{-8, -8}, P{8, -8}, P{8, 8}, P{-8, 8}, P{-8, -8}},
                                                   {P{-4, -4}, P{4, -4}, P{4, 4}, P{-4, 4}, P{-4, -4}},
                                                   {P{0, 0}, P{5, 0}, P{5, 5}, P{0, 5}, P{0, 0}}})});
    geo_show("holes-shared-edge", Geospatial{geo_ring({{P{-8, -8}, P{8, -8}, P{8, 8}, P{-8, 8}, P{-8, -8}},
                                                       {P{-4, -4}, P{0, -4}, P{0, 4}, P{-4, 4}, P{-4, -4}},
                                                       {P{0, -4}, P{4, -4}, P{4, 4}, P{0, 4}, P{0, -4}}})});
    geo_show("hole-two-shared", Geospatial{geo_ring({{P{-4, -4}, P{4, -4}, P{4, 4}, P{-4, 4}, P{-4, -4}},
                                                     {P{-4, -4}, P{1, -2}, P{4, 4}, P{-2, 1}, P{-4, -4}}})});
    geo_show("circle", Geospatial{GeoCircle{0.1, P{0.25, 0.5}}});
    geo_show("circle3", Geospatial{GeoCircle{0.5, P{0.25, 0.5, 3}}});
    geo_show("circle-neg", Geospatial{GeoCircle{-0.1, P{0.25, 0.5}}});
    geo_show("circle-nan", Geospatial{GeoCircle{std::nan(""), P{0.25, 0.5}}});
    geo_show("circle-oob", Geospatial{GeoCircle{0.1, P{0.25, -91}}});
    geo_show("circle-zero", Geospatial{GeoCircle{0, P{0.5, 0.5}}});

    // GeoBox <-> polygon
    GeoBox box{P{-1, -2}, P{3, 4}};
    alloc_begin();
    GeoPolygon bp = box.to_polygon();
    alloc_end("to_polygon");
    for (auto& r : bp.points)
        for (auto& p : r)
            std::printf("  to_polygon (%g %g %g)\n", p.longitude, p.latitude, p.altitude);
    auto show_fp = [](const char* what, const GeoPolygon& poly) {
        auto b = GeoBox::from_polygon(poly);
        if (b)
            std::printf("  from_polygon %s: (%g %g %g) (%g %g %g)\n", what, b->lo.longitude, b->lo.latitude,
                        b->lo.altitude, b->hi.longitude, b->hi.latitude, b->hi.altitude);
        else
            std::printf("  from_polygon %s: none\n", what);
    };
    show_fp("box", bp);
    show_fp("reversed", geo_ring({{P{-1, -2}, P{3, -2}, P{3, 4}, P{-1, 4}, P{-1, -2}}}));
    show_fp("skewed", geo_ring({{P{-1, -2}, P{3, -2}, P{3, 4}, P{-1, 5}, P{-1, -2}}}));
    show_fp("open", geo_ring({{P{-1, -2}, P{3, -2}, P{3, 4}, P{-1, 4}, P{-1, -3}}}));
    show_fp("four", geo_ring({{P{-1, -2}, P{3, -2}, P{3, 4}, P{-1, -2}}}));
    show_fp("two-rings", geo_ring({bp.points[0], bp.points[0]}));
    show_fp("nan-alt", geo_ring({{P{-1, -2, 1}, P{-1, 4, 1}, P{3, 4}, P{3, -2}, P{-1, -2, 1}}}));
    std::printf("  GeoPoint== %d %d %d\n", int(P{1, 2} == P{1, 2}), int(P{1, 2, 3} == P{1, 2}),
                int(P{std::nan(""), 2} == P{std::nan(""), 2}));

    // Storage in an embedded GeoPoint class.
    char tmpl[] = "/tmp/unwind_geoXXXXXX";
    const std::string dir = mkdtemp(tmpl);
    auto db = DB::create(make_in_realm_history(), dir + "/g.realm");
    auto tr = db->start_write();
    auto loc = tr->add_table("class_Location", Table::Type::Embedded);
    loc->add_column(type_String, "type");
    loc->add_column_list(type_Double, "coordinates");
    auto plain = tr->add_table("class_Plain");
    plain->add_column(type_Int, "v");
    auto bad = tr->add_table("class_Bad", Table::Type::Embedded);
    bad->add_column(type_String, "type");
    auto bad2 = tr->add_table("class_Bad2", Table::Type::Embedded);
    bad2->add_column(type_Int, "x");
    bad2->add_column_list(type_Double, "coordinates");
    auto t = tr->add_table("class_R");
    ColKey c_loc = t->add_column(*loc, "location");
    ColKey c_plain = t->add_column(*plain, "plain");
    ColKey c_bad = t->add_column(*bad, "bad");
    ColKey c_bad2 = t->add_column(*bad2, "bad2");
    ColKey c_int = t->add_column(type_Int, "i");
    for (auto [what, c] : {std::pair{"location", c_loc}, {"plain", c_plain}, {"bad", c_bad}, {"bad2", c_bad2},
                           {"int", c_int}, {"none", ColKey()}}) {
        alloc_begin();
        bool g = Geospatial::is_geospatial(t, c);
        alloc_end("is_geospatial");
        std::printf("  is_geospatial %s %d\n", what, int(g));
    }
    std::printf("  is_geospatial null-table %d\n", int(Geospatial::is_geospatial(TableRef(), c_loc)));

    auto show_link = [&](const char* what, Obj o) {
        Obj link = o.get_linked_object(c_loc);
        alloc_begin();
        Geospatial g = Geospatial::from_link(link);
        alloc_end("from_link");
        std::string gs = g.to_string();
        if (link) {
            alloc_begin();
            auto p = Geospatial::point_from_obj(link);
            auto p2 = Geospatial::point_from_obj(link, loc->get_column_key("type"), loc->get_column_key("coordinates"));
            alloc_end("point_from_obj");
            std::printf("  %s from_link %s", what, gs.c_str());
            if (p)
                std::printf(" point (%g %g %g)", p->longitude, p->latitude, p->altitude);
            else
                std::printf(" point none");
            std::printf(" %d", int(p2.has_value()));
            auto coords = link.get_list<double>("coordinates");
            std::printf(" [");
            for (size_t i = 0; i < coords.size(); ++i)
                std::printf("%g ", coords.get(i));
            std::printf("] type '%s'", link.get<String>("type").data());
        }
        else
            std::printf("  %s from_link %s", what, gs.c_str());
        std::printf("\n");
    };
    auto store = [&](const char* what, Obj o, const Geospatial& g) {
        Obj link = o.get_linked_object(c_loc);
        if (!link)
            link = o.create_and_set_linked_object(c_loc);
        alloc_begin();
        try {
            g.assign_to(link);
            alloc_end("assign_to");
        }
        catch (const Exception& e) {
            alloc_end("assign_to");
            std::printf("  %s assign_to threw %d %s\n", what, int(e.code()), e.what());
        }
        show_link(what, o);
    };
    std::vector<Obj> objs;
    for (int i = 0; i < 4; ++i)
        objs.push_back(t->create_object());
    show_link("unset", objs[0]);
    store("2d", objs[0], Geospatial{P{12.5, -3.25}});
    store("3d over 2d", objs[0], Geospatial{P{1, 2, 3}});
    store("2d over 3d", objs[0], Geospatial{P{4, 5}});
    store("3d", objs[1], Geospatial{P{-170, 80, -1}});
    store("box", objs[1], Geospatial{GeoBox{P{0, 0}, P{1, 1}}});
    store("circle", objs[1], Geospatial{GeoCircle{1, P{0, 0}}});
    store("polygon", objs[1], Geospatial{geo_ring({{P{0, 0}, P{1, 0}, P{1, 1}, P{0, 0}}})});
    store("2d obj2", objs[2], Geospatial{P{0.5, 0.75}});
    store("2d obj3", objs[3], Geospatial{P{50, 50}});
    {
        Obj l = objs[3].get_linked_object(c_loc);
        l.set("type", "pOiNt");
        show_link("mixed-case", objs[3]);
        l.set("type", "Pointy");
        show_link("bad type", objs[3]);
        l.set("type", "Poinx");
        show_link("bad type2", objs[3]);
        l.set("type", "Point");
        l.get_list<double>("coordinates").remove(1, 2);
        show_link("one coord", objs[3]);
        l.get_list<double>("coordinates").clear();
        show_link("no coords", objs[3]);
    }
    store("null", objs[3], Geospatial{});
    show_link("after null", objs[3]);
    {
        auto o = t->create_object();
        Obj b = o.create_and_set_linked_object(c_bad);
        alloc_begin();
        try {
            Geospatial{P{1, 2}}.assign_to(b);
        }
        catch (const Exception& e) {
            alloc_end("assign_to bad");
            std::printf("  bad assign_to threw %d %s\n", int(e.code()), e.what());
        }
        Obj b2 = o.create_and_set_linked_object(c_bad2);
        alloc_begin();
        try {
            Geospatial{P{1, 2}}.assign_to(b2);
        }
        catch (const Exception& e) {
            alloc_end("assign_to bad2");
            std::printf("  bad2 assign_to threw %d %s\n", int(e.code()), e.what());
        }
        Geospatial gb = Geospatial::from_link(b);
        std::printf("  bad from_link %s\n", gb.to_string().c_str());
    }

    // geoWithin through the query engine.
    for (auto [what, g] : {std::pair{"box", Geospatial{GeoBox{P{0, 0}, P{20, 20}}}},
                           {"circle", Geospatial{GeoCircle{0.05, P{1, 1}}}},
                           {"polygon", Geospatial{geo_ring({{P{-180, -89}, P{0, -89}, P{0, 89}, P{-180, 89}, P{-180, -89}}})}},
                           {"invalid", Geospatial{GeoCircle{-1, P{1, 1}}}}}) {
        alloc_begin();
        try {
            size_t n = t->column<Link>(c_loc).geo_within(g).count();
            geo_alloc_end("geo_within");
            std::printf("  geo_within %s %zu\n", what, n);
        }
        catch (const Exception& e) {
            geo_alloc_end("geo_within");
            std::printf("  geo_within %s threw %d %s\n", what, int(e.code()), e.what());
        }
    }
    tr->rollback();
}

// query_engine.cpp: the condition nodes. Queries run through the parser and
// the Query API over a table with indexed and unindexed string/mixed columns,
// lists, dictionaries and links; each prints its count, the matching keys,
// the description (describe/describe_condition, IN-list order) and the
// allocation log hash. Runs in a child without ASLR (needle hash order and
// heap hashing).
static void qe_run(realm::Query q, const char* label, bool do_find = true)
{
    alloc_begin();
    try {
        size_t n = q.count();
        auto tv = q.find_all();
        std::string keys;
        for (size_t i = 0; i < tv.size() && i < 40; ++i)
            keys += " " + std::to_string(tv.get_key(i).value);
        realm::Query copy(q); // clone() of every node
        size_t n2 = copy.count();
        // MixedNode<EqualIns>::find_first_local ignores its index evaluator
        // and reads m_leaf, which cluster_changed() never set: find() on an
        // indexed Mixed column with [c] crashes in the oracle (upstream bug).
        auto first = do_find ? q.find() : realm::ObjKey();
        std::string desc = q.get_description();
        g_alloc_log = false;
        std::printf("  %s: count %zu/%zu first %lld keys%s\n    desc %s\n    allocs %zu fnv %016llx\n", label, n, n2,
                    (long long)first.value, keys.c_str(), desc.c_str(), g_alloc_len,
                    (unsigned long long)gw_alloc_fnv());
    }
    catch (const realm::Exception& e) {
        g_alloc_log = false;
        std::printf("  %s: %s code %d what \"%s\" allocs %zu fnv %016llx\n", label, typeid(e).name(), int(e.code()),
                    e.what(), g_alloc_len, (unsigned long long)gw_alloc_fnv());
    }
}

static void qe_parse(realm::TableRef t, const char* query)
{
    alloc_begin();
    try {
        auto q = t->query(query);
        g_alloc_log = false;
        qe_run(q, query, std::strncmp(query, "m ==[c]", 7) != 0);
    }
    catch (const realm::Exception& e) {
        g_alloc_log = false;
        std::printf("  %s: %s code %d what \"%s\" allocs %zu fnv %016llx\n", query, typeid(e).name(), int(e.code()),
                    e.what(), g_alloc_len, (unsigned long long)gw_alloc_fnv());
    }
}

static void qe_child()
{
    using namespace realm;
    mallopt(M_PERTURB, 0x5a);
    g_gr_dir = "/nonexistent";
    Group g;
    TableKey kt, ku;
    ColKey cs, cs2, cft, cm, cm2, ci, ci2, cd, cd2, cf, cf2, cb, cb2, cts, cts2, cdec, cdec2, coid, coid2, cuu, cuu2,
        cbin, cbin2, cni, cni2, cl, cll, cdl, cls, cli, clni, clm, cld, clf, clb, clts, cldec, cloid, cluu, clbin, clni2,
        cux, cuname, cdm;
    gr_try("schema", [&] {
        auto u = g.add_table("class_U");
        ku = u->get_key();
        cux = u->add_column(type_Int, "x");
        cuname = u->add_column(type_String, "name");
        u->add_fulltext_index(cuname);
        auto t = g.add_table("class_T");
        kt = t->get_key();
        cs = t->add_column(type_String, "s", true);
        t->add_search_index(cs);
        cs2 = t->add_column(type_String, "s2", true);
        cft = t->add_column(type_String, "ft", true);
        t->add_fulltext_index(cft);
        cm = t->add_column(type_Mixed, "m", true);
        t->add_search_index(cm);
        cm2 = t->add_column(type_Mixed, "m2", true);
        ci = t->add_column(type_Int, "i");
        ci2 = t->add_column(type_Int, "i2");
        cni = t->add_column(type_Int, "ni", true);
        cni2 = t->add_column(type_Int, "ni2", true);
        cd = t->add_column(type_Double, "d", true);
        cd2 = t->add_column(type_Double, "d2", true);
        cf = t->add_column(type_Float, "f", true);
        cf2 = t->add_column(type_Float, "f2", true);
        cb = t->add_column(type_Bool, "b", true);
        cb2 = t->add_column(type_Bool, "b2", true);
        cts = t->add_column(type_Timestamp, "ts", true);
        cts2 = t->add_column(type_Timestamp, "ts2", true);
        cdec = t->add_column(type_Decimal, "dec", true);
        cdec2 = t->add_column(type_Decimal, "dec2", true);
        coid = t->add_column(type_ObjectId, "oid", true);
        coid2 = t->add_column(type_ObjectId, "oid2", true);
        cuu = t->add_column(type_UUID, "uu", true);
        cuu2 = t->add_column(type_UUID, "uu2", true);
        cbin = t->add_column(type_Binary, "bin", true);
        cbin2 = t->add_column(type_Binary, "bin2", true);
        cl = t->add_column(*u, "l");
        cll = t->add_column_list(*u, "ll");
        cdl = t->add_column_dictionary(*u, "dl");
        cdm = t->add_column_dictionary(type_Mixed, "dm", true);
        cls = t->add_column_list(type_String, "ls", true);
        cli = t->add_column_list(type_Int, "li");
        clni = t->add_column_list(type_Int, "lni", true);
        clm = t->add_column_list(type_Mixed, "lm", true);
        cld = t->add_column_list(type_Double, "ld");
        clf = t->add_column_list(type_Float, "lf");
        clb = t->add_column_list(type_Bool, "lb");
        clts = t->add_column_list(type_Timestamp, "lts");
        cldec = t->add_column_list(type_Decimal, "ldec");
        cloid = t->add_column_list(type_ObjectId, "loid");
        cluu = t->add_column_list(type_UUID, "luu");
        clbin = t->add_column_list(type_Binary, "lbin");
        clni2 = t->add_column_list(type_String, "ls2", false);
        const char* names[] = {"alpha", "Beta", "gamma", "ALPHA", "beta", "Ünïcode", "hello world", ""};
        for (int i = 0; i < 12; ++i) {
            auto o = u->create_object(ObjKey(100 + i * 3));
            o.set(cux, int64_t(i));
            o.set(cuname, StringData(names[i % 8]));
        }
        const char* strs[] = {"abc", "ABC", "aBc", "xyz", "", "abcd", "Straße", "STRASSE", "hello world", "fox"};
        for (int i = 0; i < 300; ++i) {
            auto o = t->create_object(ObjKey(i * 7 + (i % 5)));
            if (i % 11 != 3)
                o.set(cs, StringData(strs[i % 10]));
            if (i % 13 != 4)
                o.set(cs2, StringData(strs[(i * 3) % 10]));
            o.set(cft, StringData(i % 4 ? "the quick brown fox" : "hello lazy world"));
            switch (i % 6) {
                case 0: o.set(cm, Mixed(int64_t(i % 7))); o.set(cm2, Mixed(StringData(strs[i % 10]))); break;
                case 1: o.set(cm, Mixed(StringData(strs[i % 10]))); o.set(cm2, Mixed(int64_t(5))); break;
                case 2: o.set(cm, Mixed(BinaryData("abc", 3))); o.set(cm2, Mixed(BinaryData("ABC", 3))); break;
                case 3: o.set(cm, Mixed(double(i % 7))); break;
                case 4: o.set(cm, Mixed(ObjLink(ku, ObjKey(100 + (i % 12) * 3)))); o.set(cm2, Mixed(StringData("abc"))); break;
                default: break;
            }
            o.set(ci, int64_t(i % 17));
            o.set(ci2, int64_t(i % 13));
            if (i % 9)
                o.set(cni, int64_t(i % 5));
            if (i % 8)
                o.set(cni2, int64_t(i % 4));
            o.set(cd, double(i % 6) / 2);
            o.set(cd2, double(i % 4) / 2);
            o.set(cf, float(i % 3));
            o.set(cf2, float(i % 2));
            o.set(cb, bool(i % 2));
            o.set(cb2, bool(i % 3 == 0));
            o.set(cts, Timestamp(i % 5, 0));
            o.set(cts2, Timestamp(i % 3, 0));
            o.set(cdec, Decimal128(i % 4));
            o.set(cdec2, Decimal128(i % 2));
            o.set(coid, ObjectId(i % 3 ? "000000000000000000000001" : "000000000000000000000002"));
            o.set(coid2, ObjectId("000000000000000000000001"));
            o.set(cuu, UUID(i % 2 ? "01234567-89ab-cdef-0123-456789abcdef" : "11234567-89ab-cdef-0123-456789abcdef"));
            o.set(cuu2, UUID("01234567-89ab-cdef-0123-456789abcdef"));
            o.set(cbin, BinaryData(i % 2 ? "ab" : "cd", 2));
            o.set(cbin2, BinaryData("ab", 2));
            if (i % 4 != 1)
                o.set(cl, ObjKey(100 + (i % 12) * 3));
            auto ll = o.get_linklist(cll);
            for (int j = 0; j < i % 4; ++j)
                ll.add(ObjKey(100 + ((i + j) % 12) * 3));
            auto dl = o.get_dictionary(cdl);
            for (int j = 0; j < i % 3; ++j)
                dl.insert(std::string("k") + char('a' + j), ObjKey(100 + ((i * 5 + j) % 12) * 3));
            if (i % 5 == 0)
                dl.insert("n", Mixed());
            auto dm = o.get_dictionary(cdm);
            dm.insert("a", Mixed(int64_t(i % 3)));
            for (int j = 0; j < i % 5; ++j) {
                o.get_list<String>(cls).add(StringData(strs[(i + j) % 10]));
                o.get_list<Int>(cli).add(j);
                o.get_list<util::Optional<Int>>(clni).add(j % 2 ? util::Optional<Int>(j) : util::none);
                o.get_list<Mixed>(clm).add(Mixed(int64_t(j)));
                o.get_list<Double>(cld).add(j);
                o.get_list<Float>(clf).add(j);
                o.get_list<Bool>(clb).add(j % 2);
                o.get_list<Timestamp>(clts).add(Timestamp(j, 0));
                o.get_list<Decimal128>(cldec).add(Decimal128(j));
                o.get_list<ObjectId>(cloid).add(ObjectId("000000000000000000000003"));
                o.get_list<UUID>(cluu).add(UUID("01234567-89ab-cdef-0123-456789abcdef"));
                o.get_list<Binary>(clbin).add(BinaryData("x", 1));
                o.get_list<String>(clni2).add(StringData("y"));
            }
        }
        // A large cluster tree: several leaves, so do_search_index sees
        // non-advancing clusters and IndexEvaluator column results.
        ct_mem(g);
    });
    auto t = g.get_table(kt);
    auto u = g.get_table(ku);

    // StringNode<Equal> / StringNodeEqualBase (indexed and not), IN lists,
    // consumed OR chains (> 20 needles switches find_first_haystack).
    for (const char* q : {"s == 'abc'", "s == 'nope'", "s == NULL", "s == ''", "s2 == 'abc'", "s2 == NULL",
                          "s IN {'abc', 'xyz', NULL, ''}", "s2 IN {'abc', 'xyz', 'fox', NULL, '', 'abc'}",
                          "s2 == 'abc' OR s2 == 'fox' OR s2 == '' OR s2 == NULL",
                          "s == 'abc' OR s == 'xyz' OR s == 'abc'",
                          "s2 == 'a0' OR s2 == 'a1' OR s2 == 'a2' OR s2 == 'a3' OR s2 == 'a4' OR s2 == 'a5' OR "
                          "s2 == 'a6' OR s2 == 'a7' OR s2 == 'a8' OR s2 == 'a9' OR s2 == 'b0' OR s2 == 'b1' OR "
                          "s2 == 'b2' OR s2 == 'b3' OR s2 == 'b4' OR s2 == 'b5' OR s2 == 'b6' OR s2 == 'b7' OR "
                          "s2 == 'b8' OR s2 == 'b9' OR s2 == 'fox' OR s2 == 'xyz'",
                          // StringNode<EqualIns>
                          "s ==[c] 'ABC'", "s ==[c] 'straße'", "s2 ==[c] 'ABC'", "s2 ==[c] 'STRASSE'", "s2 ==[c] NULL",
                          "s ==[c] 'zzz'",
                          // StringNodeFulltext (with and without links)
                          "ft TEXT 'fox'", "ft TEXT 'hello -fox'", "ft TEXT 'nothing'", "l.name TEXT 'alpha'",
                          "ll.name TEXT 'beta'",
                          // MixedNode<Equal> / <EqualIns>, indexed (m) and not (m2)
                          "m == 3", "m == 'abc'", "m == NULL", "m == 3.0", "m2 == 'abc'", "m2 == 5", "m2 == NULL",
                          "m ==[c] 'ABC'", "m ==[c] 'aBc'", "m ==[c] 3", "m ==[c] NULL", "m2 ==[c] 'abc'",
                          "m2 ==[c] 5", "m2 ==[c] NULL", "m == B64\"YWJj\"", "m2 ==[c] B64\"YWJj\"",
                          // NotNode
                          "!(i > 5)", "NOT (s2 == 'abc')", "!(i == 3 OR i == 4)", "!(s == 'abc') AND i < 9",
                          "NOT (ni == NULL)", "!(!(i2 > 3))",
                          // ExpressionNode
                          "i + 1 > i2", "ls.@count > 2", "li.@count == 3", "lni.@size == 2", "lm.@count > 0",
                          "ld.@count == 1", "lf.@count == 2", "lb.@count > 3", "lts.@count == 4", "ldec.@count == 1",
                          "loid.@count > 1", "luu.@count == 2", "lbin.@count == 3", "ll.@count == 2",
                          "dl.@count == 1", "ls2.@count == 2", "dm.@count == 1", "ANY ll.x == 3", "ALL li > 0",
                          // TwoColumnsNode
                          "i == i2", "i > i2", "ni == ni2", "d == d2", "f == f2", "b == b2", "ts == ts2",
                          "dec == dec2", "oid == oid2", "uu == uu2", "bin == bin2", "s == s2", "m == m2",
                          "l == NULL", "l != NULL"}) {
        qe_parse(t, q);
    }

    // LinksToNode<Equal> / <NotEqual> on a single link, a list and a
    // dictionary of links.
    for (int col = 0; col < 3; ++col) {
        ColKey c = col == 0 ? cl : col == 1 ? cll : cdl;
        const char* cn = col == 0 ? "l" : col == 1 ? "ll" : "dl";
        std::string label = std::string("links_to ") + cn;
        qe_run(t->where().links_to(c, ObjKey(103)), (label + " 103").c_str());
        qe_run(t->where().links_to(c, std::vector<ObjKey>{ObjKey(106), ObjKey(130), ObjKey(999)}),
               (label + " {106,130,999}").c_str());
        qe_run(t->where().links_to(c, std::vector<ObjKey>{ObjKey()}), (label + " {null}").c_str());
        qe_run(t->where().not_links_to(c, std::vector<ObjKey>{ObjKey(103)}), ("not_" + label + " 103").c_str());
        qe_run(t->where().links_to(c, ObjKey(103)).Not(), (label + " 103 NOT").c_str());
    }
    qe_run(t->where().links_to(cm, ObjLink(ku, ObjKey(103))), "links_to m ObjLink");

    // Query::in, equal(Mixed) through the API, and an IN list without strings.
    {
        Mixed vals[] = {Mixed(StringData("abc")), Mixed(), Mixed(StringData("")), Mixed(StringData("fox"))};
        qe_run(t->where().in(cs2, vals, vals + 4), "in s2");
        qe_run(t->where().in(cs, vals, vals + 4), "in s");
        Mixed ints[] = {Mixed(int64_t(1)), Mixed(int64_t(2))};
        qe_run(t->where().in(cs2, ints, ints + 2), "in s2 ints");
        qe_run(t->where().equal(cm, Mixed(StringData("ABC")), false), "equal m ins", false);
        qe_run(t->where().equal(cm2, Mixed(BinaryData("abc", 3)), false), "equal m2 bin ins");
    }

    // ParentNode::match through eval_object, aggregates over conditions.
    gr_try("eval/aggregate", [&] {
        auto q = t->query("s2 ==[c] 'abc' AND i > 3 AND NOT (m2 == 5)");
        q.count(); // eval_object does not init the nodes itself
        size_t hits = 0;
        for (auto o : *t)
            hits += q.eval_object(o);
        auto q2 = t->query("NOT (s2 == 'xyz')");
        std::printf("    eval %zu sum %lld max %lld avg %.3f min %lld\n", hits,
                    (long long)q2.sum(ci)->get_int(), (long long)q2.max(ci)->get_int(), q2.avg(ci)->get_double(),
                    (long long)q2.min(ci)->get_int());
    });
    gr_try("malformed utf-8", [&] {
        t->where().equal(cm2, Mixed(StringData("\xff\xfe", 2)), false).count();
    });
    gr_try("in no strings", [&] {
        Mixed none[] = {Mixed(int64_t(1))};
        StringNode<Equal> node(cs2, none, none + 1);
    });
    std::fflush(stdout);
}

void query_engine_checks()
{
    std::printf("query_engine:\n");
    std::fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) {
        check(false, "query_engine fork");
        return;
    }
    if (pid == 0) {
        if (personality(ADDR_NO_RANDOMIZE) == -1)
            _exit(126);
        setenv("RQE_CHILD", "1", 1);
        setenv("GLIBC_TUNABLES", "glibc.malloc.tcache_count=0", 1);
        execl("/proc/self/exe", "unwind_probe", static_cast<char*>(nullptr));
        _exit(127);
    }
    int st = 0;
    pid_t w;
    do {
        w = waitpid(pid, &st, 0);
    } while (w < 0 && errno == EINTR);
    check(w == pid && WIFEXITED(st) && WEXITSTATUS(st) == 0, "query_engine child");
}

// --- query_expression.cpp ---
// The Subexpr columns: LinkMap over single links, lists, dictionaries and
// backlinks (multi-hop), Columns<Link>, @count / @size, ColumnsCollection
// over Mixed lists and nested Mixed collections (index paths, [*]),
// Columns<Dictionary> (keys, @keys, @values, @size), the collection
// aggregates (@min/@max/@sum/@avg) over lists, dictionaries and links, and
// list element lengths. Each query prints its count, keys, description
// and allocation hash (qe_run). Runs in a child without ASLR.
// qe_parse, plus the parse's own allocation hash (the parser builds and
// clones the Subexpr columns: LinkMap copies, init_path's growth).
static void qx_parse(realm::TableRef t, const char* query)
{
    alloc_begin();
    try {
        auto q = t->query(query);
        g_alloc_log = false;
        std::printf("  parse %s: allocs %zu fnv %016llx\n", query, g_alloc_len, (unsigned long long)gw_alloc_fnv());
        qe_run(q, query);
    }
    catch (const realm::Exception& e) {
        g_alloc_log = false;
        std::printf("  %s: %s code %d what \"%s\" allocs %zu fnv %016llx\n", query, typeid(e).name(), int(e.code()),
                    e.what(), g_alloc_len, (unsigned long long)gw_alloc_fnv());
    }
}

static void qx_child()
{
    using namespace realm;
    mallopt(M_PERTURB, 0x5a);
    g_gr_dir = "/nonexistent";
    Group g;
    TableKey ka, kb;
    gr_try("schema", [&] {
        auto b = g.add_table("class_B");
        kb = b->get_key();
        auto cbx = b->add_column(type_Int, "x");
        auto cbs = b->add_column(type_String, "s", true);
        auto cbm = b->add_column(type_Mixed, "m", true);
        auto a = g.add_table("class_A");
        ka = a->get_key();
        auto ci = a->add_column(type_Int, "i");
        auto cl = a->add_column(*b, "l");
        auto cll = a->add_column_list(*b, "ll");
        auto csl = a->add_column_set(*b, "sl");
        auto cdl = a->add_column_dictionary(*b, "dl");
        auto cself = a->add_column(*a, "self");
        auto cm = a->add_column(type_Mixed, "m", true);
        auto clm = a->add_column_list(type_Mixed, "lm", true);
        auto cls = a->add_column_list(type_String, "ls", true);
        auto clbin = a->add_column_list(type_Binary, "lbin", true);
        auto cli = a->add_column_list(type_Int, "li");
        auto cld = a->add_column_list(type_Double, "ld");
        auto cldec = a->add_column_list(type_Decimal, "ldec");
        auto cdm = a->add_column_dictionary(type_Mixed, "dm", true);
        auto cdi = a->add_column_dictionary(type_Int, "di");
        auto cds = a->add_column_dictionary(type_String, "ds", true);
        const char* names[] = {"alpha", "beta", "gamma", "", "hello world", "Straße"};
        for (int i = 0; i < 10; ++i) {
            auto o = b->create_object(ObjKey(50 + i * 2));
            o.set(cbx, int64_t(i));
            if (i % 4)
                o.set(cbs, StringData(names[i % 6]));
            if (i % 3 == 0)
                o.set(cbm, Mixed(int64_t(i)));
            else if (i % 3 == 1)
                o.set(cbm, Mixed(StringData(names[i % 6])));
        }
        std::vector<Obj> objs;
        for (int i = 0; i < 120; ++i) {
            auto o = a->create_object(ObjKey(i * 3 + (i % 2)));
            objs.push_back(o);
            o.set(ci, int64_t(i % 9));
            if (i % 5 != 2)
                o.set(cl, ObjKey(50 + (i % 10) * 2));
            auto ll = o.get_linklist(cll);
            for (int j = 0; j < i % 4; ++j)
                ll.add(ObjKey(50 + ((i + j) % 10) * 2));
            auto sl = o.get_linkset(csl);
            for (int j = 0; j < i % 3; ++j)
                sl.insert(ObjKey(50 + ((i * 3 + j) % 10) * 2));
            auto dl = o.get_dictionary(cdl);
            for (int j = 0; j < i % 3; ++j)
                dl.insert(std::string("k") + char('a' + j), ObjKey(50 + ((i * 7 + j) % 10) * 2));
            if (i % 7 == 0)
                dl.insert("nul", Mixed());
            switch (i % 5) {
                case 0: {
                    o.set_collection(cm, CollectionType::List);
                    auto l = o.get_list_ptr<Mixed>(cm);
                    for (int j = 0; j < i % 4; ++j)
                        l->add(Mixed(int64_t(j + i % 3)));
                    l->insert_collection(l->size(), CollectionType::Dictionary);
                    l->get_dictionary(l->size() - 1)->insert("z", Mixed(int64_t(i % 4)));
                    break;
                }
                case 1: {
                    o.set_collection(cm, CollectionType::Dictionary);
                    auto d = o.get_dictionary_ptr(cm);
                    d->insert("a", Mixed(int64_t(i % 6)));
                    d->insert("b", Mixed(StringData(names[i % 6])));
                    d->insert_collection("c", CollectionType::List);
                    d->get_list("c")->add(Mixed(int64_t(i % 2)));
                    break;
                }
                case 2: o.set(cm, Mixed(int64_t(i % 4))); break;
                case 3: o.set(cm, Mixed(StringData(names[i % 6]))); break;
                default: break;
            }
            for (int j = 0; j < i % 5; ++j) {
                switch ((i + j) % 4) {
                    case 0: o.get_list<Mixed>(clm).add(Mixed(int64_t(j))); break;
                    case 1: o.get_list<Mixed>(clm).add(Mixed(double(j) / 2)); break;
                    case 2: o.get_list<Mixed>(clm).add(Mixed(StringData(names[j % 6]))); break;
                    default: o.get_list<Mixed>(clm).add(Mixed()); break;
                }
                if (j % 3 != 2)
                    o.get_list<String>(cls).add(StringData(names[(i + j) % 6]));
                else
                    o.get_list<String>(cls).add(StringData());
                o.get_list<Binary>(clbin).add(BinaryData("abcdef", (i + j) % 6));
                o.get_list<Int>(cli).add(int64_t(j * (i % 3)));
                o.get_list<Double>(cld).add(double(j) + 0.25);
                o.get_list<Decimal128>(cldec).add(Decimal128(j));
            }
            auto dm = o.get_dictionary(cdm);
            for (int j = 0; j < i % 4; ++j) {
                std::string k = std::string(1, char('a' + j));
                if (j == 2)
                    dm.insert(k, Mixed(StringData(names[i % 6])));
                else
                    dm.insert(k, Mixed(int64_t(i % 5 + j)));
            }
            auto di = o.get_dictionary(cdi);
            for (int j = 0; j < i % 3; ++j)
                di.insert(std::string("d") + char('0' + j), Mixed(int64_t(i % 7 - j)));
            auto ds = o.get_dictionary(cds);
            if (i % 2)
                ds.insert("name", Mixed(StringData(names[i % 6])));
        }
        for (size_t i = 0; i < objs.size(); ++i)
            if (i % 3)
                objs[i].set(cself, objs[(i * 5) % objs.size()].get_key());
    });
    auto a = g.get_table(ka);
    auto b = g.get_table(kb);
    for (const char* q :
         {// Columns<Link>, LinkCount, multi-hop LinkMap
          "l == NULL", "l != NULL", "l.x > 4", "l.s == 'beta'", "l.s == NULL", "self.l.x == 3", "self.self.i > 5",
          "self.ll.x == 2", "self == NULL", "ll.@count == 2", "ll.@size > 1", "sl.@count == 1", "dl.@count == 2",
          "self.ll.@count == 3", "ll == NULL", "ANY ll.x > 6", "ALL ll.x > 2", "NONE ll.x == 3", "ANY sl.s == 'gamma'",
          "dl.x > 5", "ALL dl.x < 4", "dl.s ==[c] 'BETA'", "self.dl.x == 1",
          // collection aggregates over links
          "ll.@max.x > 6", "ll.@min.x == 0", "ll.@sum.x > 10", "ll.@avg.x > 4.5", "sl.@max.x < 3",
          "dl.@max.x == 9", "dl.@avg.x > 2",
          // list columns: @size, aggregates, element length
          "lm.@size == 3", "lm.@count > 1", "lm.@max == 3", "lm.@min == 0", "lm.@sum > 2", "lm.@avg > 0.6",
          "li.@max > 4", "li.@min == 0", "li.@sum == 6", "li.@avg > 1", "ld.@max > 2.5", "ld.@sum < 1",
          "ldec.@sum == 6", "ldec.@avg > 1", "ls.length > 4", "ls.length == 0", "lbin.length == 3",
          "ANY ls.length > 5", "ALL lbin.length < 4", "lm[0] == 0", "lm[1] == 'beta'", "lm[FIRST] == 0",
          "lm[LAST] == NULL", "lm[SIZE] == 2", "lm[*] == 1", "ANY lm == 'alpha'", "ALL lm > 0", "NONE lm == NULL",
          "lm.@type == 'double'", "ls[0] == 'beta'", "li[1] == 2",
          // nested Mixed collections
          "m[0] == 1", "m[1] == 2", "m['a'] == 3", "m['b'] == 'beta'", "m['c'][0] == 1", "m[*] == 2",
          "m[*].z == 1", "m[0].z == 2", "m.@size == 3", "m.@count > 1", "m['c'].@size == 1", "m.@max == 4",
          "m.@sum > 3", "m.@avg > 1", "m.@type == 'list'", "m[LAST].z == 3", "m[*][*] == 1",
          // dictionaries
          "dm['a'] == 2", "dm['c'] == 'alpha'", "dm['zz'] == NULL", "dm.@keys == 'b'", "ANY dm.@keys == 'c'",
          "dm.@size == 2", "dm.@count == 3", "dm.@values == 4", "dm.@max == 6", "dm.@min == 1", "dm.@sum > 5",
          "dm.@avg > 2", "di.@max > 3", "di.@min < 0", "di.@sum == 1", "di.@avg > 2", "di['d1'] == 2",
          "di.@keys == 'd0'", "ds['name'] ==[c] 'ALPHA'", "ds.@keys == 'name'", "ds.@size == 1", "dl.@keys == 'kb'",
          "dl['ka'].x == 3", "dl.@values.x > 6", "dm[*] == 3", "ALL dm.@values > 1", "dm.@type == 'string'", "dm['b'][0][1] == 1", "dm[*][*][*] == 1", "ANY dm['a'][0]['z'][2] == NULL",
          // backlinks from the target table
          "@links.@count > 3", "@links.A.l.@count > 2", "@links.A.ll.@count == 0",
          "ANY @links.A.l.i > 7", "@links.A.dl.@count > 1", "@links.A.l.@max.i == 8",
          "@links.A.sl.@sum.i > 20"}) {
        qx_parse(std::strncmp(q, "@links", 6) == 0 ? b : a, q);
    }
    // The API builders that reach these classes directly.
    gr_try("api", [&] {
        auto c = a->column<Lst<Mixed>>(a->get_column_key("lm"));
        qe_run(a->where().and_query(c.size() == 2), "api lm.size");
        auto d = a->column<Dictionary>(a->get_column_key("dm"));
        qe_run(a->where().and_query(d.keys() == "a"), "api dm.keys");
        qe_run(a->where().and_query(d.size() > 1), "api dm.size");
        qe_run(a->where().and_query(d.max() > 3), "api dm.max");
        qe_run(a->where().and_query(d.key("b") == Mixed(int64_t(2))), "api dm.key");
        auto ll = a->column<Link>(a->get_column_key("ll"));
        qe_run(a->where().and_query(ll.count() == 1), "api ll.count");
        qe_run(a->where().and_query(ll.is_null()), "api ll.is_null", false);
    });
    // An invalid path: the parser's own errors, description untouched.
    for (const char* q : {"l.nope == 1", "dm.@keys.x == 1", "lm.@max.x == 1", "i.@count == 1"})
        qx_parse(a, q);
    std::fflush(stdout);
}

static void query_expression_checks()
{
    std::printf("query_expression:\n");
    std::fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) {
        check(false, "query_expression fork");
        return;
    }
    if (pid == 0) {
        if (personality(ADDR_NO_RANDOMIZE) == -1)
            _exit(126);
        setenv("RQX_CHILD", "1", 1);
        setenv("GLIBC_TUNABLES", "glibc.malloc.tcache_count=0", 1);
        execl("/proc/self/exe", "unwind_probe", static_cast<char*>(nullptr));
        _exit(127);
    }
    int st = 0;
    pid_t w;
    do {
        w = waitpid(pid, &st, 0);
    } while (w < 0 && errno == EINTR);
    check(w == pid && WIFEXITED(st) && WEXITSTATUS(st) == 0, "query_expression child");
}

// ---- obj.cpp (unit 98) -------------------------------------------------------
// Obj through a write transaction (so every replication call lands in the
// in-realm history that the write_to_mem hash covers): the typed setters and
// getters with nulls, defaults and errors, set_any / add_int, links and typed
// links (set_backlink / remove_backlink / replace_backlink), embedded objects
// (create_and_set_linked_object, get_parent_object, get_path, get_id,
// traverse_path), link nullification for every collection kind
// (LinkNullifier), tombstone resurrection (assign_pk_and_backlinks /
// LinkReplacer), the embedded migration (handle_multiple_backlinks_during_
// schema_migration / EmbeddedObjectLinkMigrator), collections in Mixed
// (set_collection, get_collection_ptr(Path), get_collection_by_stable_path),
// backlink queries and views, operator== (compare_values, nested lists and
// dictionaries in Mixed) and to_string. Runs in a child without ASLR, with
// tcache off and M_PERTURB, so write_to_mem hashes are stable.
static std::string ob_str(realm::Mixed m)
{
    std::ostringstream os;
    os << m;
    return os.str();
}

static void ob_dump(const char* label, const realm::Obj& o)
{
    std::printf("    %s key %lld:", label, (long long)o.get_key().value);
    auto t = o.get_table();
    for (auto c : t->get_column_keys()) {
        if (c.is_collection()) {
            auto coll = o.get_collection_ptr(c);
            std::printf(" %s[%zu]", t->get_column_name(c).data(), coll->size());
            for (size_t i = 0; i < coll->size(); ++i)
                std::printf(" %s", ob_str(coll->get_any(i)).c_str());
        }
        else {
            std::printf(" %s=%s%s", t->get_column_name(c).data(), ob_str(o.get_any(c)).c_str(),
                        o.is_null(c) ? "(n)" : "");
        }
    }
    std::printf(" bl %zu\n", o.get_backlink_count());
}

static void ob_path(const char* label, const realm::Obj& o)
{
    auto p = o.get_path();
    std::ostringstream os;
    os << p.path_from_top;
    std::printf("    %s path top %u/%lld %s id %s\n", label, p.top_table.value, (long long)p.top_objkey.value,
                os.str().c_str(), o.get_id().c_str());
    std::printf("    %s traverse:", label);
    o.traverse_path(
        [&](const realm::Obj& po, realm::ColKey c, realm::Mixed idx) {
            std::printf(" (%lld,%s,%s)", (long long)po.get_key().value, po.get_table()->get_column_name(c).data(),
                        ob_str(idx).c_str());
        },
        [&](size_t n) {
            std::printf(" [len %zu]", n);
        });
    std::printf("\n");
}

static void obj_child()
{
    using namespace realm;
    mallopt(M_PERTURB, 0x5a);
    g_gr_dir = "/nonexistent";
    const std::string path = "/tmp/unwind_obj_probe.realm";
    DB::delete_files(path, nullptr, true);
    auto db = DB::create(make_in_realm_history(), path);
    auto tr = db->start_write();
    TableRef a, b, p, e, s;
    ColKey ci, cio, cb, cbo, cf, cfo, cd, cdo, cs, cso, cbin, cts, cdec, coid, coido, cuuid, cm, cl, ce, cle, cde,
        cll, cls, cld, clm, cdm, csm, ctl, cpk, cpv, cev, cee, ces, cpl;
    gr_try("schema", [&] {
        b = tr->add_table("class_B");
        b->add_column(type_Int, "x");
        p = tr->add_table_with_primary_key("class_P", type_String, "_id");
        cpv = p->add_column(type_Int, "v");
        cpk = p->get_primary_key_column();
        e = tr->add_table("class_E", Table::Type::Embedded);
        cev = e->add_column(type_Int, "v");
        ces = e->add_column(type_String, "s", true);
        cee = e->add_column_list(type_Mixed, "lm", true);
        a = tr->add_table("class_A");
        ci = a->add_column(type_Int, "i");
        cio = a->add_column(type_Int, "io", true);
        cb = a->add_column(type_Bool, "b");
        cbo = a->add_column(type_Bool, "bo", true);
        cf = a->add_column(type_Float, "f");
        cfo = a->add_column(type_Float, "fo", true);
        cd = a->add_column(type_Double, "d");
        cdo = a->add_column(type_Double, "do", true);
        cs = a->add_column(type_String, "s");
        cso = a->add_column(type_String, "so", true);
        cbin = a->add_column(type_Binary, "bin", true);
        cts = a->add_column(type_Timestamp, "ts", true);
        cdec = a->add_column(type_Decimal, "dec", true);
        coid = a->add_column(type_ObjectId, "oid");
        coido = a->add_column(type_ObjectId, "oido", true);
        cuuid = a->add_column(type_UUID, "uuid", true);
        cm = a->add_column(type_Mixed, "m", true);
        cl = a->add_column(*b, "l");
        cpl = a->add_column(*p, "pl");
        ce = a->add_column(*e, "e");
        cle = a->add_column_list(*e, "le");
        cde = a->add_column_dictionary(*e, "de");
        cll = a->add_column_list(*b, "ll");
        cls = a->add_column_set(*b, "ls");
        cld = a->add_column_dictionary(*b, "ld");
        clm = a->add_column_list(type_Mixed, "lm", true);
        cdm = a->add_column_dictionary(type_Mixed, "dm", true);
        csm = a->add_column_set(type_Mixed, "sm", true);
        s = tr->add_table("class_S");
        s->add_column(type_String, "name");
        a->add_search_index(ci);
        a->add_search_index(cs);
        a->add_search_index(cm);
        for (int i = 0; i < 8; ++i)
            b->create_object().set("x", int64_t(i * 3));
        ct_mem(*tr);
    });
    std::vector<ObjKey> ak;
    gr_try("setters", [&] {
        for (int r = 0; r < 6; ++r) {
            auto o = a->create_object();
            ak.push_back(o.get_key());
            o.set(ci, int64_t(r * 1000 - 2500)).set(cb, r % 2 == 0).set(cf, float(r) / 3).set(cd, double(r) / 7);
            o.set(cs, StringData(r % 2 ? "odd" : std::string(40, char('a' + r)).c_str()));
            if (r % 3) {
                o.set(cio, int64_t(-r)).set(cbo, true).set(cfo, float(-r)).set(cdo, -double(r));
                o.set(cso, StringData("opt")).set(cbin, BinaryData("bin\0ary", 7));
                o.set(cts, Timestamp(r * 100, r)).set(cdec, Decimal128(r * 11));
                o.set(coido, ObjectId("0123456789abcdef01234567")).set(cuuid, UUID("01234567-89ab-cdef-0123-456789abcdef"));
            }
            o.set(coid, ObjectId("00000000000000000000000" + std::to_string(r)));
            o.set(cl, b->get_object(size_t(r)).get_key());
            o.set_any(cm, r == 0   ? Mixed(int64_t(7))
                          : r == 1 ? Mixed(StringData("mixed"))
                          : r == 2 ? Mixed(ObjLink(b->get_key(), b->get_object(size_t(7)).get_key()))
                          : r == 3 ? Mixed(2.5)
                                   : Mixed());
            ob_dump("set", o);
        }
        ct_mem(*tr);
    });
    auto ao = [&](int i) {
        return a->get_object(ak[size_t(i)]);
    };
    gr_try("set same values", [&] {
        auto o = ao(1);
        o.set(ci, o.get<int64_t>(ci)).set(cf, o.get<float>(cf)).set(cs, o.get<StringData>(cs));
        o.set(cl, o.get<ObjKey>(cl)).set_any(cm, o.get_any(cm));
        o.set(cio, util::Optional<int64_t>(5), true);
        ct_mem(*tr);
    });
    gr_try("add_int", [&] {
        auto o = ao(2);
        o.add_int(ci, 5);
        o.add_int(cio, -3);
        o.add_int(ci, std::numeric_limits<int64_t>::max());
        o.add_int(cm, 1);
        ob_dump("add_int", o);
    });
    gr_try("add_int mixed string", [&] {
        ao(1).add_int(cm, 1);
    });
    gr_try("add_int null", [&] {
        ao(0).add_int(cio, 1);
    });
    gr_try("set_null", [&] {
        auto o = ao(1);
        for (ColKey c : {cio, cbo, cfo, cdo, cso, cbin, cts, cdec, coido, cuuid, cm, cl})
            o.set_null(c);
        ob_dump("nulls", o);
    });
    gr_try("set_null not nullable", [&] {
        ao(1).set_null(cs);
    });
    gr_try("set_null int", [&] {
        ao(1).set_null(ci);
    });
    gr_try("set bad key", [&] {
        ao(1).set(cl, ObjKey(12345));
    });
    gr_try("set bad type", [&] {
        ao(1).set(cs, int64_t(1));
    });
    gr_try("set string too long", [&] {
        ao(1).set(cs, StringData(std::string(Table::max_string_size + 1, 'x')));
    });
    gr_try("typed links", [&] {
        auto o = ao(3);
        o.set_any(cm, Mixed(ObjLink(b->get_key(), b->get_object(size_t(1)).get_key())));
        o.set_any(cm, Mixed(ObjLink(b->get_key(), b->get_object(size_t(2)).get_key())));
        o.set(cm, Mixed(ObjLink(a->get_key(), ak[0])));
        std::printf("    linked %lld unresolved %d target %u\n", (long long)o.get_linked_object(cm).get_key().value,
                    int(o.is_unresolved(cl)), o.get_target_table(cl)->get_key().value);
        auto b2 = b->get_object(size_t(2));
        std::printf("    b2 backlinks %zu from A.m %zu from A.l %zu\n", b2.get_backlink_count(),
                    b2.get_backlink_count(*a, cm), b2.get_backlink_count(*a, cl));
        ct_mem(*tr);
    });
    gr_try("link to missing", [&] {
        ao(3).set(cm, Mixed(ObjLink(b->get_key(), ObjKey(999))));
    });
    gr_try("embedded", [&] {
        auto o = ao(0);
        auto em = o.create_and_set_linked_object(ce);
        em.set(cev, int64_t(11)).set(ces, StringData("top"));
        em.get_list<Mixed>(cee).add(Mixed(int64_t(1)));
        auto le = o.get_linklist(cle);
        for (int i = 0; i < 3; ++i) {
            auto x = le.create_and_insert_linked_object(size_t(i));
            x.set(cev, int64_t(20 + i));
        }
        auto de = o.get_dictionary(cde);
        auto y = de.create_and_insert_linked_object("k1");
        y.set(cev, int64_t(30));
        de.create_and_insert_linked_object("k2").set(cev, int64_t(31));
        ob_path("e", em);
        ob_path("le1", le.get_object(1));
        ob_path("de", y);
        ob_path("top", o);
        std::printf("    parent %lld / %lld\n", (long long)em.get_parent_object().get_key().value,
                    (long long)y.get_parent_object().get_key().value);
        auto em2 = o.create_and_set_linked_object(ce);
        std::printf("    replaced %lld valid %d\n", (long long)em2.get_key().value, int(em.is_valid()));
        auto em3 = o.create_and_set_linked_object(ce, true);
        ob_dump("emb", em3);
        ct_mem(*tr);
    });
    gr_try("embedded link set", [&] {
        auto x = e->get_object(0);
        ao(1).set(ce, x.get_key());
    });
    gr_try("collections", [&] {
        for (int r = 0; r < 4; ++r) {
            auto o = ao(r);
            auto ll = o.get_linklist(cll);
            auto ls = o.get_linkset(cls);
            auto ld = o.get_dictionary(cld);
            for (int j = 0; j < 4; ++j) {
                ll.add(b->get_object(size_t((r + j) % 8)).get_key());
                ls.insert(b->get_object(size_t((r * 2 + j) % 8)).get_key());
                ld.insert(std::string("k") + std::to_string(j), b->get_object(size_t((r + 2 * j) % 8)).get_key());
            }
            auto lm = o.get_list<Mixed>(clm);
            lm.add(Mixed(int64_t(r)));
            lm.add(Mixed(ObjLink(b->get_key(), b->get_object(size_t(r + 1)).get_key())));
            lm.add(Mixed(StringData("s")));
            auto dm = o.get_dictionary(cdm);
            dm.insert("x", Mixed(ObjLink(b->get_key(), b->get_object(size_t(r + 2)).get_key())));
            dm.insert("y", Mixed(double(r)));
            auto sm = o.get_set<Mixed>(csm);
            sm.insert(Mixed(ObjLink(b->get_key(), b->get_object(size_t(r + 3)).get_key())));
            sm.insert(Mixed(int64_t(r)));
        }
        auto o = ao(4);
        o.set_collection(cm, CollectionType::List);
        auto l = o.get_list_ptr<Mixed>(Path{"m"});
        l->add(Mixed(int64_t(1)));
        l->insert_collection(1, CollectionType::Dictionary);
        auto d = l->get_dictionary(1);
        d->insert("q", Mixed(ObjLink(b->get_key(), b->get_object(size_t(5)).get_key())));
        d->insert_collection("inner", CollectionType::List);
        d->get_list("inner")->add(Mixed(StringData("deep")));
        auto c1 = o.get_collection_ptr(Path{"m", 1, "inner"});
        std::printf("    path coll size %zu type %d\n", c1->size(), int(c1->get_collection_type()));
        auto sp = c1->get_stable_path();
        auto c2 = o.get_collection_by_stable_path(sp);
        std::printf("    stable coll %s size %zu\n", c2 ? "found" : "null", c2 ? c2->size() : 0);
        auto o5 = ao(5);
        o5.set_collection(cm, CollectionType::Dictionary);
        o5.get_dictionary_ptr(Path{"m"})->insert("z", Mixed(int64_t(9)));
        o5.set_collection(cm, CollectionType::Dictionary);
        o5.set_collection(cm, CollectionType::List);
        ob_dump("coll", ao(0));
        ob_dump("coll4", o);
        ct_mem(*tr);
    });
    gr_try("set_collection bad", [&] {
        ao(4).set_collection(ci, CollectionType::List);
    });
    gr_try("collection path bad", [&] {
        (void)ao(4).get_collection_ptr(Path{"m", 0, "x"});
    });
    gr_try("stale collection", [&] {
        auto o = ao(4);
        auto l = o.get_list_ptr<Mixed>(Path{"m"});
        auto d = l->get_dictionary(1);
        o.set(cm, Mixed(int64_t(3)));
        (void)d->size();
    });
    gr_try("backlinks", [&] {
        for (size_t i = 0; i < 8; ++i) {
            auto bo = b->get_object(i);
            std::printf("    b%zu count %zu has %d strong %d A.l %zu A.ll %zu A.ld %zu A.m %zu A.lm %zu", i,
                        bo.get_backlink_count(), int(bo.has_backlinks(false)), int(bo.has_backlinks(true)),
                        bo.get_backlink_count(*a, cl), bo.get_backlink_count(*a, cll), bo.get_backlink_count(*a, cld),
                        bo.get_backlink_count(*a, cm), bo.get_backlink_count(*a, clm));
            if (bo.get_backlink_count(*a, cll))
                std::printf(" first %lld", (long long)bo.get_backlink(*a, cll, 0).value);
            auto tv = bo.get_backlink_view(a, cll);
            std::printf(" view %zu:", tv.size());
            for (size_t j = 0; j < tv.size(); ++j)
                std::printf(" %lld", (long long)tv.get_key(j).value);
            std::printf("\n");
        }
        auto em = ao(0).get_linked_object(ce);
        std::printf("    embedded has strong %d\n", int(em.has_backlinks(true)));
    });
    gr_try("nullify by remove", [&] {
        b->get_object(size_t(2)).remove();
        b->get_object(size_t(4)).remove();
        for (int r = 0; r < 6; ++r)
            ob_dump("after rm", ao(r));
        ct_mem(*tr);
    });
    gr_try("nullify via invalidate", [&] {
        b->get_object(size_t(3)).invalidate();
        for (int r = 0; r < 4; ++r)
            ob_dump("after inv", ao(r));
        ct_mem(*tr);
    });
    gr_try("resurrect", [&] {
        auto pk1 = p->create_object_with_primary_key(Mixed(StringData("p1")));
        auto pk2 = p->create_object_with_primary_key(Mixed(StringData("p2")));
        pk1.set(cpv, int64_t(1));
        ao(0).set(cpl, pk1.get_key());
        ao(1).set(cpl, pk1.get_key());
        ao(2).set(cpl, pk2.get_key());
        ao(3).set_any(cm, Mixed(pk1.get_link()));
        pk1.invalidate();
        std::printf("    after invalidate: %d %d unresolved %d\n", int(ao(0).is_null(cpl)),
                    int(ao(0).get_unfiltered_link(cpl).is_unresolved()), int(ao(0).is_unresolved(cpl)));
        auto again = p->create_object_with_primary_key(Mixed(StringData("p1")));
        ob_dump("resurrected", again);
        for (int r = 0; r < 4; ++r)
            ob_dump("linking", ao(r));
        ct_mem(*tr);
    });
    gr_try("compare", [&] {
        auto x = a->create_object();
        auto y = a->create_object();
        for (auto oo : {x, y}) {
            auto o = oo;
            o.set(ci, int64_t(5)).set(cs, StringData("same"));
            o.set_collection(cm, CollectionType::List);
            auto l = o.get_list_ptr<Mixed>(Path{"m"});
            l->add(Mixed(int64_t(1)));
            l->insert_collection(1, CollectionType::Dictionary);
            l->get_dictionary(1)->insert("k", Mixed(StringData("v")));
            l->insert_collection(2, CollectionType::List);
            l->get_list(2)->add(Mixed(2.0));
            o.get_list<Mixed>(clm).add(Mixed(int64_t(3)));
            o.get_dictionary(cdm).insert("d", Mixed(int64_t(4)));
            o.get_set<Mixed>(csm).insert(Mixed(int64_t(5)));
            o.set(cl, b->get_object(size_t(0)).get_key());
        }
        std::printf("    x==y %d x==x %d\n", int(x == y), int(x == x));
        y.get_list_ptr<Mixed>(Path{"m", 2})->add(Mixed(int64_t(9)));
        std::printf("    after nested change %d\n", int(x == y));
        std::printf("    cmp values %d %d\n",
                    int(x.compare_values(Mixed(int64_t(1)), Mixed(int64_t(1)), ci, y, "i")),
                    int(x.compare_values(Mixed(), Mixed(int64_t(1)), ci, y, "i")));
        std::printf("    x %s\n", x.to_string().c_str());
        auto pz = p->create_object_with_primary_key(Mixed(StringData("pz")));
        x.set(cpl, pz.get_key());
        y.set(cpl, pz.get_key());
        std::printf("    pk link cmp %d\n", int(x.compare_values(x.get_any(cpl), y.get_any(cpl), cpl, y, "pl")));
        x.remove();
        y.remove();
    });
    gr_try("migrate to embedded", [&] {
        auto t = tr->add_table("class_M");
        t->add_column(type_Int, "v");
        auto src = tr->add_table("class_Src");
        auto c1 = src->add_column(*t, "one");
        auto c2 = src->add_column_list(*t, "many");
        auto c3 = src->add_column_dictionary(*t, "dict");
        auto m0 = t->create_object().set("v", int64_t(100));
        auto m1 = t->create_object().set("v", int64_t(101));
        for (int i = 0; i < 3; ++i) {
            auto so = src->create_object();
            so.set(c1, m0.get_key());
            so.get_linklist(c2).add(m0.get_key());
            so.get_linklist(c2).add(m1.get_key());
            so.get_dictionary(c3).insert("a", m0.get_key());
        }
        t->set_table_type(Table::Type::Embedded, true);
        for (auto so : *src)
            ob_dump("src", so);
        std::printf("    M size %zu\n", t->size());
        ct_mem(*tr);
    });
    gr_try("short paths", [&] {
        auto o = ao(0);
        std::printf("    short %zu stable %zu col %lld\n", o.get_short_path().size(), o.get_stable_path().size(),
                    (long long)o.get_col_key().value);
        Path pth;
        o.add_index(pth, o.build_index(cm));
        o.add_index(pth, o.build_index(clm));
        std::ostringstream os;
        os << pth;
        std::printf("    add_index %s\n", os.str().c_str());
    });
    tr->commit();
    auto rt = db->start_read();
    ct_mem(*rt);
    rt.reset();
    tr.reset();
    db.reset();
    DB::delete_files(path, nullptr, true);
}

void obj_checks()
{
    std::printf("obj:\n");
    std::fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) {
        check(false, "obj fork");
        return;
    }
    if (pid == 0) {
        if (personality(ADDR_NO_RANDOMIZE) == -1)
            _exit(126);
        setenv("ROBJ_CHILD", "1", 1);
        setenv("GLIBC_TUNABLES", "glibc.malloc.tcache_count=0", 1);
        execl("/proc/self/exe", "unwind_probe", static_cast<char*>(nullptr));
        _exit(127);
    }
    int st = 0;
    pid_t w;
    do {
        w = waitpid(pid, &st, 0);
    } while (w < 0 && errno == EINTR);
    check(w == pid && WIFEXITED(st) && WEXITSTATUS(st) == 0, "obj child");
}


// --- collection_parent.cpp ---
// Every Set<T> instantiation the hybrid now defines (the fifteen scalar
// element types), reached only through the vtables the factory installs and
// through volatile pointers-to-member (a plain call would bind to the probe's
// own inline copies): inserts and erases (duplicates, nulls, the invalid-null
// throw), lookups, the aggregates, sort/distinct, clones, clear, and a
// detached accessor. Then the factories for every list/set/dictionary column
// kind (including the "Property not a set" throw), PathElement/Path
// printing, StablePath::is_prefix_of, generate_key and the nesting limit.
// Each step prints its results and its exact allocation sequence.

static std::string cp_mixed(const realm::Mixed& m)
{
    std::ostringstream os;
    os << m;
    return os.str();
}
static std::string cp_opt(const realm::util::Optional<realm::Mixed>& m)
{
    return m ? cp_mixed(*m) : std::string("none");
}

using CpCB = realm::CollectionBase;
using CpSB = realm::SetBase;
static decltype(&CpSB::size) volatile cp_size = &CpSB::size;
static realm::Mixed (realm::Collection::*volatile cp_get_any)(size_t) const = &CpSB::get_any;
static decltype(&CpSB::is_null) volatile cp_is_null = &CpSB::is_null;
static decltype(&CpSB::find_any) volatile cp_find_any = &CpSB::find_any;
static decltype(&CpSB::insert_any) volatile cp_insert_any = &CpSB::insert_any;
static decltype(&CpSB::erase_any) volatile cp_erase_any = &CpSB::erase_any;
static decltype(&CpSB::insert_null) volatile cp_insert_null = &CpSB::insert_null;
static decltype(&CpSB::erase_null) volatile cp_erase_null = &CpSB::erase_null;
static decltype(&CpSB::clear) volatile cp_clear = &CpSB::clear;
static decltype(&CpSB::min) volatile cp_min = &CpSB::min;
static decltype(&CpSB::max) volatile cp_max = &CpSB::max;
static decltype(&CpSB::sum) volatile cp_sum = &CpSB::sum;
static decltype(&CpSB::avg) volatile cp_avg = &CpSB::avg;
static decltype(&CpSB::sort) volatile cp_sort = &CpSB::sort;
static decltype(&CpSB::distinct) volatile cp_distinct = &CpSB::distinct;
static decltype(&CpSB::clone) volatile cp_clone = &CpSB::clone;
static decltype(&CpSB::clone_collection) volatile cp_clone_collection = &CpSB::clone_collection;

static void cp_dump(const char* label, CpSB& s)
{
    size_t n = (s.*cp_size)();
    std::printf("    %s size %zu:", label, n);
    for (size_t i = 0; i < n; ++i)
        std::printf(" %s%s", cp_mixed((s.*cp_get_any)(i)).c_str(), (s.*cp_is_null)(i) ? "(null)" : "");
    std::printf("\n");
}

static void cp_aggs(CpSB& s)
{
    size_t ndx = 777, cnt = 777;
    auto mn = (s.*cp_min)(&ndx);
    std::printf("    min %s ndx %zu", cp_opt(mn).c_str(), ndx);
    ndx = 777;
    auto mx = (s.*cp_max)(&ndx);
    std::printf(" max %s ndx %zu", cp_opt(mx).c_str(), ndx);
    auto sm = (s.*cp_sum)(&cnt);
    std::printf(" sum %s cnt %zu", cp_opt(sm).c_str(), cnt);
    cnt = 777;
    auto av = (s.*cp_avg)(&cnt);
    std::printf(" avg %s cnt %zu\n", cp_opt(av).c_str(), cnt);
    auto mn2 = (s.*cp_min)(nullptr);
    auto mx2 = (s.*cp_max)(nullptr);
    auto sm2 = (s.*cp_sum)(nullptr);
    auto av2 = (s.*cp_avg)(nullptr);
    std::printf("    min/max/sum/avg without out-params %s %s %s %s\n", cp_opt(mn2).c_str(), cp_opt(mx2).c_str(),
                cp_opt(sm2).c_str(), cp_opt(av2).c_str());
}

template <class T>
static void cp_typed(CpSB& sb, T v, T nul)
{
    auto& s = static_cast<realm::Set<T>&>(sb);
    static decltype(&realm::Set<T>::insert) volatile ins = &realm::Set<T>::insert;
    static decltype(&realm::Set<T>::erase) volatile era = &realm::Set<T>::erase;
    auto r1 = (s.*ins)(v);
    auto r2 = (s.*ins)(v);
    auto r3 = (s.*era)(v);
    auto r4 = (s.*era)(v);
    std::printf("    typed insert %zu/%d %zu/%d erase %zu/%d %zu/%d\n", r1.first, r1.second, r2.first, r2.second,
                r3.first, r3.second, r4.first, r4.second);
    try {
        auto r = (s.*ins)(nul);
        std::printf("    typed insert null %zu/%d\n", r.first, r.second);
    }
    catch (const realm::Exception& e) {
        std::printf("    typed insert null threw %s code %d \"%s\"\n", typeid(e).name(), int(e.code()), e.what());
    }
}

static void cp_set_ops(const char* label, realm::Obj& o, realm::ColKey col, const std::vector<realm::Mixed>& vals,
                       void (*typed)(CpSB&))
{
    using namespace realm;
    std::printf("  set %s:\n", label);
    SetBasePtr sp;
    gr_try("create", [&] {
        sp = o.get_setbase_ptr(col);
    });
    CpSB& s = *sp;
    gr_try("insert_any", [&] {
        std::printf("   ");
        for (auto& v : vals) {
            auto r = (s.*cp_insert_any)(v);
            std::printf(" %zu/%d", r.first, r.second);
        }
        auto r = (s.*cp_insert_null)();
        std::printf(" null %zu/%d\n", r.first, r.second);
    });
    cp_dump("after insert", s);
    gr_try("find_any", [&] {
        std::printf("   ");
        for (auto& v : vals)
            std::printf(" %zd", ssize_t((s.*cp_find_any)(v)));
        std::printf(" null %zd\n", ssize_t((s.*cp_find_any)(Mixed())));
    });
    const bool aggs = std::strcmp(label, "link") != 0; // the oracle aborts on Set<ObjKey>::sum
    if (aggs)
        gr_try("aggregates", [&] {
            cp_aggs(s);
        });
    gr_try("sort/distinct", [&] {
        std::vector<size_t> idx(12, 0);
        (s.*cp_sort)(idx, true);
        std::printf("    asc");
        for (auto i : idx)
            std::printf(" %zu", i);
        (s.*cp_sort)(idx, false);
        std::printf(" desc");
        for (auto i : idx)
            std::printf(" %zu", i);
        std::vector<size_t> d;
        (s.*cp_distinct)(d, util::none);
        std::printf(" distinct %zu", d.size());
        (s.*cp_distinct)(d, false);
        std::printf(" first %zu\n", d.empty() ? size_t(999) : d[0]);
    });
    gr_try("get out of range", [&] {
        (void)(s.*cp_get_any)(1000);
    });
    gr_try("clone", [&] {
        auto c = (s.*cp_clone)();
        auto cc = (s.*cp_clone_collection)();
        std::printf("    clone size %zu clone_collection size %zu use %ld\n", (c.get()->*cp_size)(),
                    (static_cast<CpSB*>(cc.get())->*cp_size)(), cc.use_count());
    });
    gr_try("typed", [&] {
        typed(s);
    });
    gr_try("erase_any", [&] {
        std::printf("   ");
        for (size_t i = 0; i < vals.size(); i += 2) {
            auto r = (s.*cp_erase_any)(vals[i]);
            std::printf(" %zd/%d", ssize_t(r.first), r.second);
        }
        auto r = (s.*cp_erase_null)();
        std::printf(" null %zd/%d\n", ssize_t(r.first), r.second);
    });
    cp_dump("after erase", s);
    gr_try("clear", [&] {
        (s.*cp_clear)();
        (s.*cp_clear)();
        if (aggs)
            cp_aggs(s);
    });
    cp_dump("after clear", s);
}

#define CP_TYPED(T, v, nul) [](CpSB& s) { cp_typed<T>(s, v, nul); }

static void cp_child()
{
    using namespace realm;
    mallopt(M_PERTURB, 0x5a);
    g_gr_dir = "/nonexistent";
    const std::string path = "/tmp/unwind_cp_probe.realm";
    DB::delete_files(path, nullptr, true);
    auto db = DB::create(make_in_realm_history(), path);
    auto tr = db->start_write();
    TableRef t, b;
    std::map<std::string, ColKey> c;
    const std::pair<DataType, const char*> types[] = {
        {type_Int, "int"},         {type_Bool, "bool"},     {type_Float, "float"},
        {type_Double, "double"},   {type_String, "string"}, {type_Binary, "binary"},
        {type_Timestamp, "ts"},    {type_Decimal, "dec"},   {type_ObjectId, "oid"},
        {type_UUID, "uuid"},       {type_Mixed, "mixed"},
    };
    gr_try("schema", [&] {
        b = tr->add_table("class_B");
        b->add_column(type_Int, "x");
        t = tr->add_table("class_T");
        for (auto& [ty, name] : types) {
            std::string n = name;
            c["s" + n + "?"] = t->add_column_set(ty, "s" + n + "?", true);
            if (ty != type_Mixed) {
                c["s" + n] = t->add_column_set(ty, "s" + n, false);
                c["l" + n] = t->add_column_list(ty, "l" + n, false);
            }
            c["l" + n + "?"] = t->add_column_list(ty, "l" + n + "?", true);
            c["d" + n + "?"] = t->add_column_dictionary(ty, "d" + n + "?", true);
        }
        c["slink"] = t->add_column_set(*b, "slink");
        c["llink"] = t->add_column_list(*b, "llink");
        c["dlink"] = t->add_column_dictionary(*b, "dlink");
        c["plain"] = t->add_column(type_Int, "plain");
        for (int i = 0; i < 4; ++i)
            b->create_object().set("x", int64_t(i));
    });
    Obj o = t->create_object();
    const Timestamp ts1(100, 5), ts2(-3, 9), ts0(0, 0);
    const ObjectId oid1("0123456789abcdef01234567"), oid2("00000000000000000000000a");
    const UUID u1("01234567-89ab-cdef-0123-456789abcdef"), u2("00000000-0000-0000-0000-000000000002");
    std::vector<Mixed> ints{int64_t(5), int64_t(-7), int64_t(5), int64_t(1) << 40, int64_t(0)};
    std::vector<Mixed> bools{true, false, true};
    std::vector<Mixed> floats{2.5f, -1.0f, 2.5f, 1e30f, 0.0f};
    std::vector<Mixed> doubles{2.5, -1.0, 2.5, 1e300, -0.0};
    std::vector<Mixed> tss{ts1, ts2, ts1, ts0};
    std::vector<Mixed> decs{Decimal128(12), Decimal128("1.5"), Decimal128(12), Decimal128(-3)};
    std::vector<Mixed> oids{oid1, oid2, oid1};
    std::vector<Mixed> uuids{u1, u2, u1};
    std::vector<Mixed> strs{StringData("abc"), StringData("a string longer than sixteen bytes"), StringData("abc")};
    std::vector<Mixed> bins{BinaryData("b\0n", 3), BinaryData("xy", 2)};
    std::vector<Mixed> mixeds{int64_t(3), StringData("m"), 2.5, Mixed(), int64_t(3)};
    cp_set_ops("int", o, c["sint"], ints, CP_TYPED(int64_t, 42, 0));
    cp_set_ops("int?", o, c["sint?"], ints, CP_TYPED(std::optional<int64_t>, 42, std::nullopt));
    cp_set_ops("bool", o, c["sbool"], bools, CP_TYPED(bool, true, false));
    cp_set_ops("bool?", o, c["sbool?"], bools, CP_TYPED(std::optional<bool>, false, std::nullopt));
    cp_set_ops("float", o, c["sfloat"], floats, CP_TYPED(float, 9.5f, null::get_null_float<float>()));
    cp_set_ops("float?", o, c["sfloat?"], floats, CP_TYPED(std::optional<float>, 9.5f, std::nullopt));
    cp_set_ops("double", o, c["sdouble"], doubles, CP_TYPED(double, 9.5, null::get_null_float<double>()));
    cp_set_ops("double?", o, c["sdouble?"], doubles, CP_TYPED(std::optional<double>, 9.5, std::nullopt));
    cp_set_ops("ts", o, c["sts"], tss, CP_TYPED(Timestamp, Timestamp(7, 7), Timestamp()));
    cp_set_ops("ts?", o, c["sts?"], tss, CP_TYPED(Timestamp, Timestamp(7, 7), Timestamp()));
    cp_set_ops("dec", o, c["sdec"], decs, CP_TYPED(Decimal128, Decimal128(77), Decimal128(realm::null())));
    cp_set_ops("dec?", o, c["sdec?"], decs, CP_TYPED(Decimal128, Decimal128(77), Decimal128(realm::null())));
    cp_set_ops("oid", o, c["soid"], oids, CP_TYPED(ObjectId, ObjectId("ffffffffffffffffffffffff"), ObjectId()));
    cp_set_ops("oid?", o, c["soid?"], oids, CP_TYPED(std::optional<ObjectId>, ObjectId("00000000000000000000000b"), std::nullopt));
    cp_set_ops("uuid", o, c["suuid"], uuids, CP_TYPED(UUID, UUID("00000000-0000-0000-0000-000000000003"), UUID()));
    cp_set_ops("uuid?", o, c["suuid?"], uuids, CP_TYPED(std::optional<UUID>, UUID("00000000-0000-0000-0000-000000000003"), std::nullopt));
    cp_set_ops("string", o, c["sstring"], strs, [](CpSB&) {});
    cp_set_ops("binary?", o, c["sbinary?"], bins, [](CpSB&) {});
    cp_set_ops("mixed?", o, c["smixed?"], mixeds, [](CpSB&) {});
    cp_set_ops("link", o, c["slink"], {}, [](CpSB&) {});

    // Every factory branch.
    for (auto& [name, col] : c) {
        alloc_begin();
        try {
            auto cp = o.get_collection_ptr(col);
            g_alloc_log = false;
            std::printf("  collection %s: %s type %d size %zu use %ld allocs %zu fnv %016llx\n", name.c_str(),
                        cp ? "made" : "null", cp ? int(cp->get_collection_type()) : -1, cp ? cp->size() : 0,
                        cp.use_count(), g_alloc_len, (unsigned long long)gw_alloc_fnv());
        }
        catch (const std::exception& e) {
            g_alloc_log = false;
            std::printf("  collection %s threw %s\n", name.c_str(), e.what());
        }
        if (name[0] == 'l' || name[0] == 's') {
            gr_try(("setbase " + name).c_str(), [&] {
                auto sp = CollectionParent::get_setbase_ptr(col, 3);
                std::printf("    setbase %s\n", sp ? "made" : "null");
            });
        }
        if (name[0] == 'l' || name == "dmixed?") {
            gr_try(("listbase " + name).c_str(), [&] {
                auto lp = CollectionParent::get_listbase_ptr(col, 3);
                std::printf("    listbase %s size %zu\n", lp ? "made" : "null", lp ? lp->size() : 0);
            });
        }
    }

    // A detached accessor: the object is gone.
    {
        Obj o2 = t->create_object();
        auto sp = o2.get_setbase_ptr(c["sint"]);
        CpSB& s = *sp;
        (s.*cp_insert_any)(Mixed(int64_t(3)));
        o2.remove();
        gr_try("detached size/aggs", [&] {
            std::printf("    size %zu\n", (s.*cp_size)());
            cp_aggs(s);
        });
        gr_try("detached insert", [&] {
            (s.*cp_insert_any)(Mixed(int64_t(4)));
        });
        gr_try("detached clear", [&] {
            (s.*cp_clear)();
        });
    }

    gr_try("path printing", [&] {
        Path p{PathElement(c["sint"]), PathElement(0), PathElement(size_t(-1)), PathElement(17), PathElement("key"),
               PathElement::AllTag{}};
        std::ostringstream os;
        os << p;
        os << PathElement(5) << PathElement("k2");
        os.width(4);
        os << PathElement::AllTag{};
        std::printf("    %s\n", os.str().c_str());
        PathElement single(c["sint"]);
        std::ostringstream os2;
        os2 << single;
        std::printf("    %s\n", os2.str().c_str());
    });
    gr_try("stable path", [&] {
        StablePath a, bb, cc, dd;
        a.push_back(StableIndex(c["sint"], 5));
        a.push_back(StableIndex(9));
        bb.push_back(StableIndex(c["sint"], 6));
        bb.push_back(StableIndex(9));
        bb.push_back(StableIndex(4));
        cc.push_back(StableIndex(7));
        dd.push_back(StableIndex(8));
        std::printf("    %d %d %d %d %d\n", a.is_prefix_of(bb), bb.is_prefix_of(a), cc.is_prefix_of(dd),
                    cc.is_prefix_of(cc), StablePath{}.is_prefix_of(a));
    });
    gr_try("generate_key", [&] {
        std::printf("   ");
        for (size_t sz : {size_t(0), size_t(15), size_t(16), size_t(4095), size_t(4096), size_t(1) << 40})
            for (int i = 0; i < 3; ++i)
                std::printf(" %lld", (long long)CollectionParent::generate_key(sz));
        std::printf("\n");
    });
    gr_try("nested keys", [&] {
        auto d = o.get_dictionary_ptr(c["dmixed?"]);
        for (int i = 0; i < 20; ++i)
            d->insert_collection("k" + std::to_string(i), i % 2 ? CollectionType::List : CollectionType::Dictionary);
        auto sp = d->get_list("k1")->get_stable_path();
        std::printf("    stable path len %zu", sp.size());
        for (auto& e : sp)
            std::printf(" %lld", (long long)e.get_salt());
        std::printf("\n");
    });
    gr_try("nesting limit", [&] {
        auto l = o.get_list_ptr<Mixed>(c["lmixed?"]);
        l->clear();
        l->insert_collection(0, CollectionType::List);
        auto cur = l->get_list(0);
        int depth = 1;
        try {
            for (; depth < 120; ++depth) {
                cur->insert_collection(0, CollectionType::List);
                cur = cur->get_list(0);
            }
        }
        catch (const Exception& e) {
            std::printf("    depth %d threw code %d \"%s\"\n", depth, int(e.code()), e.what());
        }
    });
    tr->commit();
    tr.reset();
    db.reset();
    DB::delete_files(path, nullptr, true);
}

void collection_parent_checks()
{
    std::printf("collection_parent:\n");
    std::fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) {
        check(false, "collection_parent fork");
        return;
    }
    if (pid == 0) {
        if (personality(ADDR_NO_RANDOMIZE) == -1)
            _exit(126);
        setenv("RCP_CHILD", "1", 1);
        setenv("GLIBC_TUNABLES", "glibc.malloc.tcache_count=0", 1);
        execl("/proc/self/exe", "unwind_probe", static_cast<char*>(nullptr));
        _exit(127);
    }
    int st = 0;
    pid_t w;
    do {
        w = waitpid(pid, &st, 0);
    } while (w < 0 && errno == EINTR);
    check(w == pid && WIFEXITED(st) && WEXITSTATUS(st) == 0, "collection_parent child");
}


// --- to_json.cpp ---
// The writers (Group/Table/Obj/Mixed to_json in all three modes) over every
// column kind, links of every flavour and nested Mixed collections, and
// Obj::set_json over valid and invalid documents. Each call's output and
// exact allocation sequence are printed (the nlohmann parser's DOM, its
// error strings and its teardown are all mirrored in the hybrid).

static void tj_out(const char* label, const std::string& s)
{
    std::printf("    %s: %zu \"%s\"\n", label, s.size(), s.c_str());
}

template <class F>
static void tj_write(const char* label, F f)
{
    for (int mode = 0; mode < 3; ++mode) {
        std::ostringstream os;
        alloc_begin();
        try {
            f(os, realm::JSONOutputMode(mode));
            g_alloc_log = false;
        }
        catch (const std::exception& e) {
            g_alloc_log = false;
            std::printf("    %s mode %d threw %s\n", label, mode, e.what());
        }
        std::printf("  %s mode %d: %s\n", label, mode, os.str().c_str());
        std::printf("    allocs: %s\n", g_alloc_buf);
    }
}

// util/bson/bson.cpp: extended-JSON parse (nlohmann basic_json<LinearMap>
// and dom_elem_to_bson), accept, printing, and the Bson value operations,
// each with its allocation log; errors print their dynamic type and what().
static void bson_report(const char* what, const std::exception& e)
{
    alloc_end(what);
    std::printf("    threw %s: %s\n", typeid(e).name(), e.what());
}

static void bson_value_ops(const realm::bson::Bson& b)
{
    using realm::bson::Bson;
    try {
        alloc_begin();
        std::string j = b.toJson();
        alloc_end("toJson");
        std::printf("    json(%zu/%zu): %s\n", j.size(), j.capacity(), j.c_str());
        alloc_begin();
        std::string t = b.to_string();
        alloc_end("to_string");
        std::printf("    to_string equal: %d\n", int(t == j));
    }
    catch (const std::exception& e) {
        bson_report("print", e);
    }
    alloc_begin();
    {
        Bson c(b);
        Bson d;
        d = c;
        Bson e(std::move(c));
        Bson f(int32_t(3));
        f = std::move(e);
        // (c is moved-from: a document or array value is then null.)
        std::printf("    copy==: %d %d ne: %d\n", int(d == b), int(f == b), int(d != f));
    }
    alloc_end("copy/move/destroy");
}

// --- object-store/collection_notifications.cpp ---
#include <realm/object-store/collection_notifications.hpp>
#include <realm/object-store/object_schema.hpp>
#include <realm/object-store/property.hpp>
#include <realm/object-store/results.hpp>
#include <realm/object-store/schema.hpp>
#include <realm/object-store/shared_realm.hpp>
#include <realm/object-store/util/scheduler.hpp>

// The token's private state: the shared_ptr words and the callback id.
static void nt_report(const char* what, const realm::NotificationToken& t, bool token_set = true)
{
    void* w[3];
    std::memcpy(w, &t, sizeof w);
    long uses = w[1] ? long(*reinterpret_cast<int*>(static_cast<char*>(w[1]) + 8)) : -1;
    // A default-constructed token leaves m_token uninitialized.
    if (token_set)
        std::printf("    %s: notifier %s, uses %ld, token %llu\n", what, w[0] ? "set" : "null", uses,
                    (unsigned long long)reinterpret_cast<uintptr_t>(w[2]));
    else
        std::printf("    %s: notifier %s, uses %ld\n", what, w[0] ? "set" : "null", uses);
}

// --- object-store/object_changeset.cpp ---
#include <realm/object-store/object_changeset.hpp>

// Iteration order shows the hashtable's internal links, not just its contents.
static void ocs_dump(const char* what, const realm::ObjectChangeSet& c)
{
    std::printf("    %s: ins %zu del %zu mod %zu |", what, c.insertions_size(), c.deletions_size(),
                c.modifications_size());
    for (auto k : c.get_insertions())
        std::printf(" i%lld", (long long)k.value);
    for (auto k : c.get_deletions())
        std::printf(" d%lld", (long long)k.value);
    for (auto& m : c.get_modifications()) {
        std::printf(" m%lld[", (long long)m.first.value);
        for (auto col : m.second)
            std::printf(" %lld", (long long)col.value);
        std::printf(" ]");
    }
    std::printf("\n");
}

static void object_changeset_checks()
{
    using namespace realm;
    std::printf("object_changeset:\n");
    check(sizeof(ObjectChangeSet) == 168, "sizeof(ObjectChangeSet)");
    alloc_begin();
    {
        ObjectChangeSet a;
        for (int64_t i = 0; i < 40; ++i)
            a.insertions_add(ObjKey(i * 7));
        a.insertions_add(ObjKey(7)); // duplicate
        for (int64_t i = 100; i < 130; ++i)
            for (int64_t c = 0; c < (i % 5) + 1; ++c)
                a.modifications_add(ObjKey(i), ColKey(c * 3 + i % 2));
        a.modifications_add(ObjKey(14), ColKey(1)); // an insertion: ignored
        for (int64_t i = 0; i < 20; ++i)
            a.deletions_add(ObjKey(i * 11)); // some were insertions
        a.deletions_add(ObjKey(105));        // was modified
        ocs_dump("a", a);
        std::printf("    contains: ins14 %d ins15 %d del11 %d del12 %d\n", a.insertions_contains(ObjKey(14)),
                    a.insertions_contains(ObjKey(15)), a.deletions_contains(ObjKey(11)),
                    a.deletions_contains(ObjKey(12)));
        std::vector<ColKey> none, f1{ColKey(4)}, f2{ColKey(99), ColKey(3)};
        std::printf("    mod_contains: 101/none %d 101/f1 %d 101/f2 %d 102/f2 %d 105/none %d 999/f1 %d\n",
                    a.modifications_contains(ObjKey(101), none), a.modifications_contains(ObjKey(101), f1),
                    a.modifications_contains(ObjKey(101), f2), a.modifications_contains(ObjKey(102), f2),
                    a.modifications_contains(ObjKey(105), none), a.modifications_contains(ObjKey(999), f1));
        auto cols = a.get_columns_modified(ObjKey(104));
        std::printf("    columns(104): %zu, columns(5): %s\n", cols ? cols->size() : size_t(0),
                    a.get_columns_modified(ObjKey(5)) ? "set" : "null");
        std::printf("    removes: %d %d %d %d %d %d\n", a.insertions_remove(ObjKey(21)), a.insertions_remove(ObjKey(22)),
                    a.modifications_remove(ObjKey(110)), a.modifications_remove(ObjKey(110)),
                    a.deletions_remove(ObjKey(33)), a.deletions_remove(ObjKey(34)));
        ocs_dump("a after removes", a);
        // Erase from the middle of bucket chains, then look up and insert
        // again: stale bucket links only show on later operations.
        for (int64_t i = 0; i < 300; i += 3)
            a.insertions_remove(ObjKey(i));
        for (int64_t i = 100; i < 130; i += 2)
            a.modifications_remove(ObjKey(i));
        {
            long found = 0, sum = 0;
            for (int64_t i = 0; i < 300; ++i)
                if (a.insertions_contains(ObjKey(i)) || a.get_columns_modified(ObjKey(i))) {
                    ++found;
                    sum += i;
                }
            std::printf("    after middle erases: found %ld sum %ld\n", found, sum);
        }
        for (int64_t i = 0; i < 300; i += 6)
            a.insertions_add(ObjKey(i));
        for (int64_t i = 100; i < 130; i += 4)
            a.modifications_add(ObjKey(i), ColKey(i));
        ocs_dump("a after re-adds", a);
        // A copy (inline in the probe) must read the Rust-built tables.
        ObjectChangeSet copy = a;
        ocs_dump("copy", copy);

        // merge: other empty, this empty, then both non-empty.
        ObjectChangeSet e;
        a.merge(std::move(e));
        ocs_dump("a.merge(empty)", a);
        ObjectChangeSet b;
        b.merge(std::move(copy));
        ocs_dump("empty.merge(copy)", b);
        ocs_dump("moved-from copy", copy);
        ObjectChangeSet c;
        for (int64_t i = 200; i < 260; ++i)
            c.insertions_add(ObjKey(i));
        c.insertions_add(ObjKey(7)); // already in a
        c.deletions_add(ObjKey(500));
        c.deletions_add(ObjKey(105)); // modified-then-deleted in a; not an insertion of a
        c.deletions_add(ObjKey(101)); // modified in a
        for (int64_t i = 120; i < 140; ++i)
            c.modifications_add(ObjKey(i), ColKey(i % 7));
        a.merge(std::move(c));
        ocs_dump("a.merge(c)", a);
        ocs_dump("c after merge", c);
        a.verify();
    }
    alloc_end("changeset ops");
}

// object-store/util/scheduler.cpp: the scheduler factories (make_shared
// blocks, local vtables and RTTI) and InvocationQueue.
#include <thread>

namespace {
struct ProbeScheduler final : realm::util::Scheduler {
    void invoke(realm::util::UniqueFunction<void()>&& f) override
    {
        f();
    }
    bool is_on_thread() const noexcept override
    {
        return true;
    }
    bool is_same_as(const Scheduler* other) const noexcept override
    {
        return other == this;
    }
    bool can_invoke() const noexcept override
    {
        return true;
    }
};
int g_sched_destroyed = 0;
std::string g_sched_trace;
struct SchedCounted {
    int id;
    explicit SchedCounted(int i)
        : id(i)
    {
    }
    SchedCounted(SchedCounted&& o) noexcept
        : id(o.id)
    {
        o.id = -1;
    }
    ~SchedCounted()
    {
        if (id >= 0) {
            ++g_sched_destroyed;
            g_sched_trace += "~" + std::to_string(id) + " ";
        }
    }
};
std::shared_ptr<realm::util::Scheduler> probe_factory()
{
    g_sched_trace += "factory ";
    return realm::util::Scheduler::make_dummy();
}
} // namespace

static void sched_report(const char* what, const std::shared_ptr<realm::util::Scheduler>& s)
{
    std::printf("    %s: type %s use %ld can_invoke %d on_thread %d same_self %d same_null %d\n", what,
                typeid(*s).name(), s.use_count(), s->can_invoke(), s->is_on_thread(), s->is_same_as(s.get()),
                s->is_same_as(nullptr));
}

static void scheduler_checks()
{
    using namespace realm;
    using util::Scheduler;
    std::printf("scheduler:\n");
    check(sizeof(util::InvocationQueue) == 64, "sizeof(InvocationQueue)");
    alloc_begin();
    {
        auto d1 = Scheduler::make_dummy();
        auto d2 = Scheduler::make_dummy();
        auto f1 = Scheduler::make_frozen(VersionID(5, 2));
        auto f2 = Scheduler::make_frozen(VersionID(5, 3));
        auto f3 = Scheduler::make_frozen(VersionID(6, 2));
        auto g1 = Scheduler::make_generic();
        auto g2 = Scheduler::make_generic();
        std::shared_ptr<Scheduler> g3;
        std::thread([&] {
            g3 = Scheduler::make_generic();
        }).join();
        auto p = std::make_shared<ProbeScheduler>();
        sched_report("dummy", d1);
        sched_report("frozen", f1);
        sched_report("generic", g1);
        sched_report("generic other thread", g3);
        sched_report("probe", p);
        std::shared_ptr<Scheduler> all[] = {d1, d2, f1, f2, f3, g1, g2, g3, p};
        std::string m;
        for (auto& a : all) {
            for (auto& b : all)
                m += a->is_same_as(b.get()) ? '1' : '0';
            m += ' ';
        }
        std::printf("    same_as matrix: %s\n", m.c_str());
        bool other = true;
        std::thread([&] {
            other = g1->is_on_thread();
        }).join();
        std::printf("    generic on another thread: %d\n", other);
        int ran = 0;
        d1->invoke([&ran, c = SchedCounted(1)] {
            ++ran;
        });
        f1->invoke([&ran, c = SchedCounted(2)] {
            ++ran;
        });
        g1->invoke([&ran, c = SchedCounted(3)] {
            ++ran;
        });
        std::printf("    invoke ran %d destroyed %d\n", ran, g_sched_destroyed);
        std::weak_ptr<Scheduler> w = f2;
        f2.reset();
        std::printf("    weak expired %d\n", w.expired());
    }
    alloc_end("schedulers");
    alloc_begin();
    {
        Scheduler::set_default_factory(probe_factory);
        auto d = Scheduler::make_default();
        sched_report("default (factory)", d);
        Scheduler::set_default_factory(Scheduler::make_generic);
        auto g = Scheduler::make_default();
        sched_report("default (generic)", g);
        std::printf("    trace: %s\n", g_sched_trace.c_str());
        g_sched_trace.clear();
    }
    alloc_end("default factory");
    Scheduler::set_default_factory(Scheduler::make_platform_default);
    report_terminate_full("platform default", [] {
        Scheduler::make_default();
    });
    alloc_begin();
    {
        util::InvocationQueue q;
        std::vector<int> order;
        g_sched_destroyed = 0;
        for (int i = 0; i < 9; ++i)
            q.push([&order, i, c = SchedCounted(10 + i)] {
                order.push_back(i);
            });
        util::UniqueFunction<void()> empty_after;
        q.invoke_all();
        std::printf("    order:");
        for (int i : order)
            std::printf(" %d", i);
        std::printf(" | destroyed %d trace %s\n", g_sched_destroyed, g_sched_trace.c_str());
        g_sched_trace.clear();
        q.invoke_all(); // empty
        order.clear();
        for (int i = 0; i < 5; ++i)
            q.push([&order, i, c = SchedCounted(30 + i)] {
                order.push_back(i);
                if (i == 2)
                    throw std::runtime_error("callable 2 threw");
            });
        try {
            q.invoke_all();
            std::printf("    no throw\n");
        }
        catch (const std::exception& e) {
            std::printf("    caught: %s\n", e.what());
        }
        std::printf("    order:");
        for (int i : order)
            std::printf(" %d", i);
        std::printf(" | trace %s\n", g_sched_trace.c_str());
        g_sched_trace.clear();
        order.clear();
        q.push([&order] {
            order.push_back(99);
        });
        q.push([&q, &order] {
            order.push_back(100);
            q.push([&order] {
                order.push_back(101);
            });
        });
        q.invoke_all();
        q.invoke_all();
        std::printf("    reentrant order:");
        for (int i : order)
            std::printf(" %d", i);
        std::printf("\n");
        for (int i = 0; i < 3; ++i)
            q.push([c = SchedCounted(50 + i)] {});
    } // queue destroyed with pending functions
    std::printf("    pending destroyed: %s\n", g_sched_trace.c_str());
    g_sched_trace.clear();
    alloc_end("invocation queue");
}

// object-store/class.cpp: Class construction, object creation and lookup.
#include <realm/object-store/class.hpp>

template <class F>
static void class_try(const char* what, F&& f)
{
    try {
        f();
        std::printf("    %s: no throw\n", what);
    }
    catch (const std::exception& e) {
        std::printf("    %s: %s\n", what, e.what());
    }
}

static void class_checks()
{
    using namespace realm;
    std::printf("class:\n");
    check(sizeof(Class) == 40, "sizeof(Class)");
    char tmpl[] = "/tmp/rclXXXXXX";
    std::string dir = mkdtemp(tmpl);
    RealmConfig cfg;
    cfg.path = dir + "/cl.realm";
    cfg.schema = Schema{
        {"P", {{"id", PropertyType::Int, Property::IsPrimary{true}}, {"v", PropertyType::Int}}},
        {"S", {{"name", PropertyType::String, Property::IsPrimary{true}}}},
        {"Q", {{"v", PropertyType::Int}}},
    };
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    auto realm = Realm::get_shared_realm(cfg);
    const ObjectSchema* ps = &*realm->schema().find("P");
    const ObjectSchema* ss = &*realm->schema().find("S");
    const ObjectSchema* qs = &*realm->schema().find("Q");
    alloc_begin();
    {
        Class p(realm, ps);
        Class s(realm, ss);
        Class q(realm, qs);
        std::printf("    realm use_count %ld | p key %u n %zu embedded %d | q key %u n %zu\n", realm.use_count(),
                    p.get_key().value, p.num_objects(), p.is_embedded(), q.get_key().value, q.num_objects());
        realm->begin_transaction();
        auto r1 = p.create_object(Mixed(5));
        auto r2 = p.create_object(Mixed(5));
        auto r3 = p.create_object(Mixed(-7));
        std::printf("    pk 5: key %lld created %d | again: key %lld created %d | pk -7: key %lld created %d\n",
                    (long long)r1.first.get_key().value, r1.second, (long long)r2.first.get_key().value, r2.second,
                    (long long)r3.first.get_key().value, r3.second);
        auto s1 = s.create_object(Mixed("abc"));
        std::printf("    S abc: key %lld created %d\n", (long long)s1.first.get_key().value, s1.second);
        class_try("S null pk", [&] {
            s.create_object(Mixed(StringData()));
        });
        Obj g1 = p.get_object(Mixed(-7));
        Obj g2 = p.get_object(Mixed(99));
        Obj g3 = s.get_object(Mixed("abc"));
        std::printf("    get -7: key %lld valid %d | get 99: key %lld valid %d | get abc: key %lld\n",
                    (long long)g1.get_key().value, g1.is_valid(), (long long)g2.get_key().value, g2.is_valid(),
                    (long long)g3.get_key().value);
        for (int i = 0; i < 3; ++i) {
            Obj o = q.create_object();
            std::printf("    q create: key %lld\n", (long long)o.get_key().value);
        }
        class_try("create_object() on a pk table", [&] {
            p.create_object();
        });
        class_try("create_object(\"x\") on an int pk", [&] {
            p.create_object(Mixed("x"));
        });
        class_try("create_object(1) on a table without pk", [&] {
            q.create_object(Mixed(1));
        });
        std::printf("    after: p n %zu q n %zu\n", p.num_objects(), q.num_objects());
        realm->cancel_transaction();
        class_try("create_object outside a write", [&] {
            q.create_object();
        });
    }
    alloc_end("class");
    auto keep = realm;
    realm->close();
    class_try("Class on a closed realm", [&] {
        Class c(realm, ps);
    });
    std::printf("    realm use_count after %ld\n", realm.use_count());
}

// object-store/impl/weak_realm_notifier.cpp
#include <realm/object-store/impl/weak_realm_notifier.hpp>

namespace {
struct QueueScheduler final : realm::util::Scheduler {
    std::vector<realm::util::UniqueFunction<void()>> pending;
    bool on_thread = true;
    bool throw_on_invoke = false;
    int id = 0;
    void invoke(realm::util::UniqueFunction<void()>&& f) override
    {
        if (throw_on_invoke)
            throw std::runtime_error("invoke threw");
        pending.push_back(std::move(f));
    }
    bool is_on_thread() const noexcept override
    {
        return on_thread;
    }
    bool is_same_as(const Scheduler* other) const noexcept override
    {
        auto o = dynamic_cast<const QueueScheduler*>(other);
        return o && o->id == id;
    }
    bool can_invoke() const noexcept override
    {
        return false;
    }
    int run()
    {
        auto fs = std::move(pending);
        pending.clear();
        for (auto& f : fs)
            f();
        return int(fs.size());
    }
};
} // namespace

static void weak_realm_notifier_checks()
{
    using namespace realm;
    using _impl::WeakRealmNotifier;
    std::printf("weak_realm_notifier:\n");
    check(sizeof(WeakRealmNotifier) == 48, "sizeof(WeakRealmNotifier)");
    char tmpl[] = "/tmp/rwnXXXXXX";
    std::string dir = mkdtemp(tmpl);
    auto sched = std::make_shared<QueueScheduler>();
    sched->id = 1;
    auto same = std::make_shared<QueueScheduler>();
    same->id = 1;
    auto other = std::make_shared<QueueScheduler>();
    other->id = 2;
    RealmConfig cfg;
    cfg.path = dir + "/wn.realm";
    cfg.schema = Schema{{"T", {{"v", PropertyType::Int}}}};
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = sched;
    auto realm = Realm::get_shared_realm(cfg);
    // A second Realm on the same file keeps the coordinator (and its
    // commit-helper thread, whose exit frees 16 bytes at a racy point)
    // alive until the allocation log is closed.
    RealmConfig cfg2 = cfg;
    cfg2.scheduler = util::Scheduler::make_dummy();
    auto holder = Realm::get_shared_realm(cfg2);
    alloc_begin();
    {
        long base = realm.use_count();
        long sbase = sched.use_count();
        WeakRealmNotifier n(realm, true);
        WeakRealmNotifier n2(realm, false);
        std::printf("    use_count realm +%ld sched +%ld | for_realm %d %d | expired %d | realm() same %d\n",
                    realm.use_count() - base, sched.use_count() - sbase, n.is_for_realm(realm.get()),
                    n.is_for_realm(nullptr), n.expired(), n.realm().get() == realm.get());
        std::printf("    cached: same %d same-id %d other %d null %d | uncached same %d\n",
                    n.is_cached_for_scheduler(sched), n.is_cached_for_scheduler(same),
                    n.is_cached_for_scheduler(other), n.is_cached_for_scheduler(nullptr),
                    n2.is_cached_for_scheduler(sched));
        std::printf("    on_thread %d", n.scheduler_is_on_thread());
        sched->on_thread = false;
        std::printf(" off %d\n", n.scheduler_is_on_thread());
        sched->on_thread = true;
        n.notify();
        n2.notify();
        std::printf("    pending %zu sched +%ld\n", sched->pending.size(), sched.use_count() - sbase);
        std::printf("    ran %d\n", sched->run());
        n.bind_to_scheduler();
        std::printf("    rebind sched +%ld\n", sched.use_count() - sbase);
        sched->throw_on_invoke = true;
        try {
            n.notify();
            std::printf("    notify: no throw\n");
        }
        catch (const std::exception& e) {
            std::printf("    notify: %s | pending %zu\n", e.what(), sched->pending.size());
        }
        sched->throw_on_invoke = false;
        n.notify();
        WeakRealmNotifier* n3 = new WeakRealmNotifier(realm, true);
        auto keep_sched = sched;
        realm->close();
        realm.reset();
        std::printf("    after reset: expired %d %d | realm() null %d\n", n.expired(), n3->expired(), !n.realm());
        std::printf("    ran after reset %d\n", sched->run());
        n3->notify();
        delete n3;
        std::printf("    ran after delete %d\n", sched->run());
    }
    alloc_end("weak_realm_notifier");
    holder->close();
}

// ---- object-store/index_set.cpp ---------------------------------------------
#include <realm/object-store/index_set.hpp>
using realm::IndexSet;

static uint64_t is_fnv(uint64_t h, uint64_t v)
{
    for (int i = 0; i < 8; ++i) {
        h ^= (v >> (8 * i)) & 0xff;
        h *= 1099511628211ull;
    }
    return h;
}

// Ranges, plus every chunk's begin/end/count/size (reached through the
// iterator's outer()), hashed so that bookkeeping bugs show up too.
static void is_dump(const char* what, IndexSet& s)
{
    uint64_t h = 1469598103934665603ull;
    size_t ranges = 0, chunks = 0;
    const void* last_outer = nullptr;
    std::string head;
    for (auto it = s.begin(), end = s.end(); it != end; ++it) {
        h = is_fnv(h, it->first);
        h = is_fnv(h, it->second);
        if (ranges < 6)
            head += std::to_string(it->first) + "-" + std::to_string(it->second) + " ";
        ++ranges;
        auto outer = it.outer();
        if (&*outer != last_outer) {
            last_outer = &*outer;
            ++chunks;
            h = is_fnv(h, outer->begin);
            h = is_fnv(h, outer->end);
            h = is_fnv(h, outer->count);
            h = is_fnv(h, outer->data.size());
            h = is_fnv(h, outer->data.capacity());
        }
    }
    std::printf("    %s: ranges %zu chunks %zu count %zu [%s] h %016llx\n", what, ranges, chunks, s.count(), head.c_str(),
                (unsigned long long)h);
}

static void index_set_checks()
{
    std::printf("index_set:\n");
    std::printf("    npos %zu\n", IndexSet::npos);
    alloc_begin();
    IndexSet a = {1, 2, 3, 7, 9, 8, 20, 5, 3};
    alloc_end("ctor");
    is_dump("a", a);
    std::printf("    contains %d %d %d %d\n", a.contains(0), a.contains(3), a.contains(4), a.contains(20));
    std::printf("    count %zu %zu %zu %zu %zu\n", a.count(), a.count(2, 8), a.count(4, 5), a.count(0, 100), a.count(21, 30));
    std::printf("    shift %zu %zu %zu | unshift %zu %zu\n", a.shift(0), a.shift(4), a.shift(10), a.unshift(6), a.unshift(30));

    // Ascending disjoint adds: push_back fills chunks to max_size, then new chunks.
    alloc_begin();
    IndexSet big;
    for (size_t i = 0; i < 600; ++i)
        big.add(4 * i);
    alloc_end("big push_back");
    is_dump("big", big);
    // Middle inserts: ensure_space splits full chunks.
    alloc_begin();
    for (size_t i = 0; i < 300; ++i)
        big.add(4 * (i * 2) + 2);
    alloc_end("big split");
    is_dump("big split", big);
    std::printf("    big count %zu %zu %zu %zu\n", big.count(3, 2001), big.count(1000, 1010), big.count(0, 4000),
                big.count(511, 3333));
    std::printf("    big shift %zu unshift %zu\n", big.shift(777), big.unshift(1001));
    // Joins and merges.
    alloc_begin();
    for (size_t i = 0; i < 100; ++i) {
        big.add(4 * i + 1);
        big.add(4 * i + 3);
    }
    alloc_end("big joins");
    is_dump("big joins", big);

    alloc_begin();
    IndexSet b = big;
    b.insert_at(5, 3);
    is_dump("insert_at in", b);
    b.insert_at(1000 + 3, 2);
    b.insert_at(1003 + 2, 1);
    is_dump("insert_at gap", b);
    b.shift_for_insert_at(2, 4);
    is_dump("shift_for_insert_at split", b);
    b.shift_for_insert_at(1500, 1);
    b.shift_for_insert_at(100000, 1);
    is_dump("shift_for_insert_at", b);
    b.erase_at(0);
    b.erase_at(3);
    b.erase_at(1203);
    b.erase_at(999999);
    is_dump("erase_at", b);
    size_t eu1 = b.erase_or_unshift(17);
    size_t eu2 = b.erase_or_unshift(1601);
    size_t eu3 = b.erase_or_unshift(999999);
    std::printf("    erase_or_unshift %zu %zu %zu\n", eu1, eu2, eu3);
    is_dump("erase_or_unshift", b);
    b.remove(6, 1);
    b.remove(200, 40);
    b.remove(1301, 1);
    is_dump("remove", b);
    b.remove(IndexSet{1, 2, 3, 500, 501, 502, 1700, 2000, 2001});
    is_dump("remove set", b);
    alloc_end("b edits");

    // Split a range from the inside (do_remove split + insert).
    alloc_begin();
    IndexSet r;
    r.set(100);
    r.remove(40, 10);
    r.remove(IndexSet{60, 61, 70});
    alloc_end("remove split");
    is_dump("remove split", r);
    std::printf("    add_shifted %zu %zu %zu\n", r.add_shifted(39), r.add_shifted(45), r.add_shifted(200));
    is_dump("add_shifted", r);

    alloc_begin();
    IndexSet c = {1, 5, 9};
    c.add(IndexSet{2, 3, 4, 10, 30});
    is_dump("add set", c);
    c.add_shifted_by(IndexSet{0, 6, 7}, IndexSet{0, 2, 7, 8, 40, 41});
    is_dump("add_shifted_by", c);
    c.add_shifted_by(IndexSet{}, IndexSet{});
    alloc_end("add set");

    // insert_at(IndexSet): copy-assign into an empty set (fresh buffer, then
    // one reusing the capacity left by clear()), then the merging builder.
    alloc_begin();
    IndexSet d;
    d.insert_at(big);
    is_dump("insert_at copy", d);
    d.clear();
    d.insert_at(IndexSet{3, 4, 9});
    is_dump("insert_at copy reuse", d);
    d.insert_at(IndexSet{0, 5, 6, 20});
    is_dump("insert_at merge", d);
    d.insert_at(IndexSet{});
    alloc_end("insert_at set");

    // Builder overflow: few existing ranges, many positions.
    alloc_begin();
    IndexSet e = {1};
    IndexSet many;
    for (size_t i = 0; i < 700; ++i)
        many.add(3 * i + 2);
    e.insert_at(many);
    alloc_end("builder overflow");
    is_dump("builder overflow", e);

    alloc_begin();
    IndexSet f = big;
    f.shift_for_insert_at(IndexSet{0, 1, 50, 51, 52, 900, 4000});
    is_dump("shift_for_insert_at set", f);
    f.shift_for_insert_at(IndexSet{1000000});
    f.erase_at(IndexSet{0, 2, 5, 6, 7, 100, 101, 102, 2600});
    is_dump("erase_at set", f);
    f.add_shifted_by(IndexSet{3, 4, 500}, many);
    is_dump("add_shifted_by big", f);
    f.set(0);
    is_dump("set 0", f);
    f.set(12);
    is_dump("set 12", f);
    alloc_end("f");

    // Erase everything one by one from the front (chunk erase paths).
    alloc_begin();
    IndexSet g = big;
    size_t n = 0;
    while (!g.empty() && n < 5000) {
        g.erase_at(0);
        ++n;
    }
    alloc_end("erase all");
    std::printf("    erased %zu\n", n);
    alloc_begin();
    IndexSet h = big;
    for (size_t i = 0; i < 400; ++i)
        h.remove(1200 - 3 * i, 2);
    alloc_end("remove many");
    is_dump("remove many", h);
}

// ---- object-store/impl/object_notifier.cpp ----------------------------------
#include <realm/object-store/object.hpp>
#include <realm/object-store/impl/realm_coordinator.hpp>

// Records "Creating ObjectNotifier for ..." lines (from the text on, past the
// DB logger's prefix) and counts the "ObjectNotifier ... ran in N us" lines,
// whose durations vary.
struct OnRecorder : realm::util::Logger {
    std::string created;
    int ran = 0;
    void do_log(const realm::util::LogCategory&, Level, const std::string& msg) override
    {
        auto p = msg.find("Creating ObjectNotifier");
        if (p != std::string::npos)
            created += "[" + msg.substr(p) + "]";
        else if (msg.find("ObjectNotifier") != std::string::npos && msg.find(" ran in ") != std::string::npos)
            ++ran;
    }
};

static std::string on_changes(const realm::CollectionChangeSet& c)
{
    std::string s = "del " + std::to_string(c.deletions.count()) + " ins " + std::to_string(c.insertions.count()) +
                    " mod " + std::to_string(c.modifications.count()) + " cols {";
    std::vector<std::pair<int64_t, size_t>> cols;
    for (auto& [k, v] : c.columns)
        cols.push_back({k, v.count()});
    std::sort(cols.begin(), cols.end());
    for (auto& [k, n] : cols)
        s += std::to_string(k & 0xffff) + ":" + std::to_string(n) + " ";
    return s + "}";
}

static void object_notifier_checks()
{
    using namespace realm;
    std::printf("object_notifier:\n");
    char tmpl[] = "/tmp/ronXXXXXX";
    std::string dir = mkdtemp(tmpl);
    // The DB logger's prefix carries an id derived from the DB's address, so
    // log message sizes differ between the stacks: allocations are only
    // logged while the notification category is below debug.
    auto old_level = util::LogCategory::notification.get_default_level_threshold();
    auto orig_logger = util::Logger::get_default_logger();
    auto rec = std::make_shared<OnRecorder>();
    util::Logger::set_default_logger(rec);

    RealmConfig cfg;
    cfg.path = dir + "/on.realm";
    cfg.schema = Schema{
        {"A",
         {{"id", PropertyType::Int, Property::IsPrimary{true}},
          {"v", PropertyType::Int},
          {"s", PropertyType::String},
          {"link", PropertyType::Object | PropertyType::Nullable, "B"}}},
        {"B", {{"x", PropertyType::Int}, {"y", PropertyType::Int}}},
    };
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    {
        auto realm = Realm::get_shared_realm(cfg);
        RealmConfig cfg2 = cfg;
        cfg2.scheduler = util::Scheduler::make_dummy();
        auto holder = Realm::get_shared_realm(cfg2);
        auto coord = _impl::RealmCoordinator::get_coordinator(cfg.path);
        auto advance = [&] {
            coord->on_change();
            realm->notify();
        };
        auto& group = realm->read_group();
        TableRef ta = group.get_table("class_A");
        TableRef tb = group.get_table("class_B");
        ColKey cv = ta->get_column_key("v"), cs = ta->get_column_key("s"), cl = ta->get_column_key("link");
        ColKey cx = tb->get_column_key("x"), cy = tb->get_column_key("y");
        realm->begin_transaction();
        Obj b1 = tb->create_object().set(cx, 1);
        Obj b2 = tb->create_object().set(cx, 2);
        Obj a1 = ta->create_object_with_primary_key(1).set(cv, 10).set(cl, b1.get_key());
        Obj a2 = ta->create_object_with_primary_key(2).set(cv, 20);
        Obj a3 = ta->create_object_with_primary_key(3).set(cv, 30);
        realm->commit_transaction();

        std::string log;
        auto cb = [&](const char* name) {
            return [&log, name](CollectionChangeSet c) {
                log += std::string("      ") + name + ": " + on_changes(c) + "\n";
            };
        };
        alloc_begin();
        Object o1(realm, a1);
        NotificationToken t1 = o1.add_notification_callback(cb("o1 all"));
        alloc_end("add callback");
        NotificationToken t1v = o1.add_notification_callback(cb("o1 v"), KeyPathArray{{{ta->get_key(), cv}}});
        util::LogCategory::notification.set_default_level_threshold(util::Logger::Level::debug);
        rec->set_level_threshold(util::Logger::Level::debug);
        Object o2(realm, a2);
        NotificationToken t2 = o2.add_notification_callback(cb("o2 link.x"),
                                                            KeyPathArray{{{ta->get_key(), cl}, {tb->get_key(), cx}}});
        Object o3(realm, a3);
        NotificationToken t3 = o3.add_notification_callback(cb("o3 all"));
        std::printf("    created: %s\n", rec->created.c_str());
        log.clear();
        advance();
        std::printf("    logged run:\n%s    run logs %d\n", log.c_str(), rec->ran);
        util::LogCategory::notification.set_default_level_threshold(old_level);
        rec->set_level_threshold(old_level);

        auto step = [&](const char* what, auto&& f) {
            log.clear();
            if (f) {
                realm->begin_transaction();
                f();
                realm->commit_transaction();
            }
            alloc_begin();
            advance();
            alloc_end(what);
            std::printf("    %s:\n%s", what, log.c_str());
        };
        std::function<void()> none;
        step("initial", none);
        step("a1.v", std::function<void()>([&] { a1.set(cv, 11); }));
        step("a1.s", std::function<void()>([&] { a1.set(cs, "str"); }));
        step("a1.v+s", std::function<void()>([&] { a1.set(cv, 12).set(cs, "t"); }));
        step("a2 link b2", std::function<void()>([&] { a2.set(cl, b2.get_key()); }));
        step("b2.x", std::function<void()>([&] { b2.set(cx, 22); }));
        step("b2.y", std::function<void()>([&] { b2.set(cy, 7); }));
        step("b1.x", std::function<void()>([&] { b1.set(cx, 5); }));
        step("other table only", std::function<void()>([&] { tb->create_object(); }));
        step("a3 untouched, a2.v", std::function<void()>([&] { a2.set(cv, 21); }));
        step("delete a3", std::function<void()>([&] { a3.remove(); }));
        step("after delete", std::function<void()>([&] { a1.set(cv, 13); }));
        step("delete a1", std::function<void()>([&] { a1.remove(); }));
        step("no-op", none);
        std::printf("    run logs %d\n", rec->ran);
        alloc_begin();
        t1 = {};
        t1v = {};
        t2 = {};
        t3 = {};
        alloc_end("tokens dropped");
        advance();
        realm->close();
        holder->close();
    }
    util::Logger::set_default_logger(orig_logger);
    util::LogCategory::notification.set_default_level_threshold(old_level);
    Realm::delete_files(cfg.path);
    rmdir(dir.c_str());
}

// ---- object-store/impl/list_notifier.cpp ------------------------------------
#include <realm/object-store/list.hpp>
#include <realm/object-store/set.hpp>
#include <realm/object-store/dictionary.hpp>

struct LnRecorder : realm::util::Logger {
    std::string created;
    int ran = 0;
    void do_log(const realm::util::LogCategory&, Level, const std::string& msg) override
    {
        auto p = msg.find("Creating CollectionNotifier");
        if (p != std::string::npos)
            created += "[" + msg.substr(p) + "]";
        else if (msg.find("ListNotifier") != std::string::npos && msg.find(" ran in ") != std::string::npos)
            ++ran;
    }
};

static std::string ln_set(const realm::IndexSet& s)
{
    std::string r = "{";
    for (auto [b, e] : s)
        r += std::to_string(b) + "-" + std::to_string(e) + " ";
    return r + "}";
}

static std::string ln_changes(const realm::CollectionChangeSet& c)
{
    std::string s = "del " + ln_set(c.deletions) + " ins " + ln_set(c.insertions) + " mod " +
                    ln_set(c.modifications) + " new " + ln_set(c.modifications_new) + " mv [";
    for (auto& m : c.moves)
        s += std::to_string(m.from) + ">" + std::to_string(m.to) + " ";
    s += "] root_del " + std::to_string(c.collection_root_was_deleted) + " cleared " +
         std::to_string(c.collection_was_cleared);
    return s;
}

static void list_notifier_checks()
{
    using namespace realm;
    std::printf("list_notifier:\n");
    char tmpl[] = "/tmp/rlnXXXXXX";
    std::string dir = mkdtemp(tmpl);
    auto old_level = util::LogCategory::notification.get_default_level_threshold();
    auto orig_logger = util::Logger::get_default_logger();
    auto rec = std::make_shared<LnRecorder>();
    util::Logger::set_default_logger(rec);

    RealmConfig cfg;
    cfg.path = dir + "/ln.realm";
    cfg.schema = Schema{
        {"A",
         {{"id", PropertyType::Int, Property::IsPrimary{true}},
          {"links", PropertyType::Object | PropertyType::Array, "B"},
          {"ints", PropertyType::Int | PropertyType::Array},
          {"iset", PropertyType::Int | PropertyType::Set},
          {"idict", PropertyType::Int | PropertyType::Dictionary},
          {"mixed", PropertyType::Mixed | PropertyType::Nullable}}},
        {"B", {{"x", PropertyType::Int}, {"y", PropertyType::Int}}},
    };
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    {
        auto realm = Realm::get_shared_realm(cfg);
        RealmConfig cfg2 = cfg;
        cfg2.scheduler = util::Scheduler::make_dummy();
        auto holder = Realm::get_shared_realm(cfg2);
        auto coord = _impl::RealmCoordinator::get_coordinator(cfg.path);
        auto advance = [&] {
            coord->on_change();
            realm->notify();
        };
        auto& group = realm->read_group();
        TableRef ta = group.get_table("class_A");
        TableRef tb = group.get_table("class_B");
        ColKey cli = ta->get_column_key("links"), cin = ta->get_column_key("ints"),
               cse = ta->get_column_key("iset"), cdi = ta->get_column_key("idict"),
               cmx = ta->get_column_key("mixed");
        ColKey cx = tb->get_column_key("x"), cy = tb->get_column_key("y");
        realm->begin_transaction();
        std::vector<Obj> bs;
        for (int i = 0; i < 6; ++i)
            bs.push_back(tb->create_object().set(cx, i));
        Obj a1 = ta->create_object_with_primary_key(1);
        Obj a2 = ta->create_object_with_primary_key(2);
        {
            auto ll = a1.get_linklist(cli);
            for (int i = 0; i < 4; ++i)
                ll.add(bs[i].get_key());
            auto il = a1.get_list<Int>(cin);
            for (int i = 0; i < 5; ++i)
                il.add(i * 10);
            a1.get_set<Int>(cse).insert(3);
            a1.get_dictionary(cdi).insert("k", 1);
            a1.set_collection(cmx, CollectionType::List);
            auto ml = a1.get_list_ptr<Mixed>(cmx);
            ml->add(Mixed(1));
            ml->insert_collection(1, CollectionType::List);
            ml->get_list(1)->add(Mixed(7));
            ml->add(Mixed("s"));
            a2.get_linklist(cli).add(bs[5].get_key());
        }
        realm->commit_transaction();

        std::string log;
        auto cb = [&](const char* name) {
            return [&log, name](CollectionChangeSet c) {
                log += std::string("      ") + name + ": " + ln_changes(c) + "\n";
            };
        };
        alloc_begin();
        List links(realm, a1, cli);
        NotificationToken t1 = links.add_notification_callback(cb("links"));
        alloc_end("add callback");
        List ints(realm, a1, cin);
        NotificationToken t2 = ints.add_notification_callback(cb("ints"));
        util::LogCategory::notification.set_default_level_threshold(util::Logger::Level::debug);
        rec->set_level_threshold(util::Logger::Level::debug);
        object_store::Set iset(realm, a1, cse);
        NotificationToken t3 = iset.add_notification_callback(cb("iset"));
        object_store::Dictionary idict(realm, a1, cdi);
        NotificationToken t4 = idict.add_notification_callback(cb("idict"));
        List mixed(realm, a1, cmx);
        NotificationToken t5 = mixed.add_notification_callback(cb("mixed"));
        List nested(realm, a1.get_list_ptr<Mixed>(cmx)->get_list(1));
        NotificationToken t6 = nested.add_notification_callback(cb("nested"));
        List links2(realm, a2, cli);
        NotificationToken t7 = links2.add_notification_callback(cb("links2 x"), KeyPathArray{{{tb->get_key(), cx}}});
        std::printf("    created: %s\n", rec->created.c_str());
        log.clear();
        advance();
        std::printf("    logged run:\n%s    run logs %d\n", log.c_str(), rec->ran);
        util::LogCategory::notification.set_default_level_threshold(old_level);
        rec->set_level_threshold(old_level);

        auto step = [&](const char* what, std::function<void()> f) {
            log.clear();
            if (f) {
                realm->begin_transaction();
                f();
                realm->commit_transaction();
            }
            alloc_begin();
            advance();
            alloc_end(what);
            std::printf("    %s:\n%s", what, log.c_str());
        };
        std::function<void()> none;
        step("initial", none);
        step("b1.x", [&] { bs[1].set(cx, 11); });
        step("b5.y", [&] { bs[5].set(cy, 3); });
        step("b5.x", [&] { bs[5].set(cx, 15); });
        step("links move+mod", [&] {
            a1.get_linklist(cli).move(0, 3);
            bs[0].set(cx, 100);
        });
        step("links insert+mod", [&] {
            a1.get_linklist(cli).insert(1, bs[4].get_key());
            bs[4].set(cy, 1);
        });
        step("ints ops", [&] {
            auto il = a1.get_list<Int>(cin);
            il.set(1, 99);
            il.insert(0, 5);
            il.remove(3);
        });
        step("set+dict", [&] {
            a1.get_set<Int>(cse).insert(8);
            a1.get_dictionary(cdi).insert("k", 2);
            a1.get_dictionary(cdi).insert("j", 3);
        });
        step("nested mod", [&] { a1.get_list_ptr<Mixed>(cmx)->get_list(1)->add(Mixed(8)); });
        step("mixed top", [&] { a1.get_list_ptr<Mixed>(cmx)->set(0, Mixed(2)); });
        step("delete target b2", [&] { bs[2].remove(); });
        step("no-op", none);
        step("delete a1", [&] { a1.remove(); });
        step("after delete", [&] { bs[3].set(cx, 33); });
        step("again", [&] { bs[3].set(cx, 34); });
        std::printf("    run logs %d\n", rec->ran);
        alloc_begin();
        t1 = {};
        t2 = {};
        t3 = {};
        t4 = {};
        t5 = {};
        t6 = {};
        t7 = {};
        alloc_end("tokens dropped");
        advance();
        realm->close();
        holder->close();
    }
    util::Logger::set_default_logger(orig_logger);
    util::LogCategory::notification.set_default_level_threshold(old_level);
    Realm::delete_files(cfg.path);
    rmdir(dir.c_str());
}

// ---- object-store/collection.cpp ---------------------------------------------
#include <realm/object-store/results.hpp>

struct ProbeColl final : realm::object_store::Collection {
    using Collection::Collection;
    ProbeColl(const ProbeColl& o)
        : Collection(o)
    {
    }
    ProbeColl(ProbeColl&& o)
        : Collection(std::move(o))
    {
    }
    ProbeColl& operator=(const ProbeColl& o)
    {
        Collection::operator=(o);
        return *this;
    }
    ProbeColl& operator=(ProbeColl&& o)
    {
        Collection::operator=(std::move(o));
        return *this;
    }
    realm::Mixed get_any(size_t ndx) const override
    {
        return m_coll_base->get_any(ndx);
    }
    size_t find_any(realm::Mixed) const override
    {
        return realm::npos;
    }
    using Collection::hash;
    using Collection::record_audit_read;
    using Collection::validate;
    bool embedded() const
    {
        return m_is_embedded;
    }
    bool has_notifier() const
    {
        return bool(m_notifier);
    }
    std::string state() const
    {
        return std::string("type ") + std::to_string(int(m_type)) + " realm " + (m_realm ? "y" : "n") + " coll " +
               (m_coll_base ? "y" : "n") + " emb " + std::to_string(m_is_embedded) + " notif " +
               (m_notifier ? "y" : "n");
    }

private:
    const char* type_name() const noexcept override
    {
        return "ProbeColl";
    }
};

static void os_collection_checks()
{
    using namespace realm;
    std::printf("os_collection:\n");
    char tmpl[] = "/tmp/rcoXXXXXX";
    std::string dir = mkdtemp(tmpl);
    RealmConfig cfg;
    cfg.path = dir + "/co.realm";
    cfg.schema = Schema{
        {"A",
         {{"id", PropertyType::Int, Property::IsPrimary{true}},
          {"links", PropertyType::Object | PropertyType::Array, "B"},
          {"embs", PropertyType::Object | PropertyType::Array, "E"},
          {"ints", PropertyType::Int | PropertyType::Array | PropertyType::Nullable},
          {"iset", PropertyType::Int | PropertyType::Set},
          {"idict", PropertyType::Int | PropertyType::Dictionary},
          {"mixed", PropertyType::Mixed | PropertyType::Nullable}}},
        {"B", {{"x", PropertyType::Int}, {"name", PropertyType::String}}},
        {"C", {{"z", PropertyType::Int}}},
        {"E", ObjectSchema::ObjectType::Embedded, {{"e", PropertyType::Int}}},
    };
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    auto report = [](const char* what, auto&& f) {
        try {
            f();
            std::printf("    %s: ok\n", what);
        }
        catch (const Exception& e) {
            std::printf("    %s: %s code %d [%s]\n", what, util::demangle(typeid(e).name()).c_str(), int(e.code()),
                        e.what());
        }
    };
    {
        auto realm = Realm::get_shared_realm(cfg);
        RealmConfig cfg2 = cfg;
        cfg2.scheduler = util::Scheduler::make_dummy();
        auto holder = Realm::get_shared_realm(cfg2);
        auto coord = _impl::RealmCoordinator::get_coordinator(cfg.path);
        auto advance = [&] {
            coord->on_change();
            realm->notify();
        };
        auto& group = realm->read_group();
        TableRef ta = group.get_table("class_A");
        TableRef tb = group.get_table("class_B");
        TableRef tc = group.get_table("class_C");
        ColKey cli = ta->get_column_key("links"), cem = ta->get_column_key("embs"),
               cin = ta->get_column_key("ints"), cse = ta->get_column_key("iset"),
               cdi = ta->get_column_key("idict"), cmx = ta->get_column_key("mixed");
        ColKey cx = tb->get_column_key("x"), cn = tb->get_column_key("name");
        realm->begin_transaction();
        std::vector<Obj> bs;
        for (int i = 0; i < 4; ++i)
            bs.push_back(tb->create_object().set(cx, 10 - i).set(cn, std::string("n") + char('d' - i)));
        Obj c1 = tc->create_object();
        Obj a1 = ta->create_object_with_primary_key(1);
        Obj a2 = ta->create_object_with_primary_key(2);
        {
            auto ll = a1.get_linklist(cli);
            for (auto& b : bs)
                ll.add(b.get_key());
            a1.get_linklist(cem).create_and_insert_linked_object(0).set("e", 4);
            auto il = a1.get_list<util::Optional<Int>>(cin);
            for (int i = 0; i < 5; ++i)
                il.add(i * 3 % 7);
            a1.get_set<Int>(cse).insert(3);
            a1.get_dictionary(cdi).insert("k", 1);
            a1.set_collection(cmx, CollectionType::List);
            auto ml = a1.get_list_ptr<Mixed>(cmx);
            ml->add(Mixed(1));
            ml->insert_collection(1, CollectionType::List);
            ml->insert_collection(2, CollectionType::Dictionary);
        }
        realm->commit_transaction();

        Object oa1(realm, a1);
        auto& os = *realm->schema().find("A");
        alloc_begin();
        ProbeColl links(oa1, os.property_for_name("links"));
        alloc_end("ctor object+property");
        std::printf("    links: %s\n", links.state().c_str());
        alloc_begin();
        ProbeColl embs(realm, a1, cem);
        alloc_end("ctor obj+col");
        std::printf("    embs: %s\n", embs.state().c_str());
        ProbeColl ints(realm, a1, cin);
        std::printf("    ints: %s\n", ints.state().c_str());
        auto setp = a1.get_collection_ptr(cse);
        alloc_begin();
        ProbeColl iset(realm, *setp);
        alloc_end("ctor clone base");
        std::printf("    iset: %s\n", iset.state().c_str());
        alloc_begin();
        ProbeColl idict(realm, a1.get_collection_ptr(cdi));
        alloc_end("ctor base ptr");
        std::printf("    idict: %s\n", idict.state().c_str());
        ProbeColl mixed(realm, a1, cmx);
        std::printf("    mixed: %s\n", mixed.state().c_str());
        ProbeColl blank(PropertyType::Int | PropertyType::Nullable);
        std::printf("    blank: %s valid %d\n", blank.state().c_str(), blank.is_valid());

        for (auto* c : {&links, &embs, &ints, &iset, &idict, &mixed}) {
            std::printf("    valid %d size %zu col %lld obj %lld table %u frozen %d hash %zu\n", c->is_valid(),
                        c->size(), (long long)c->get_parent_column_key().value,
                        (long long)c->get_parent_object_key().value, c->get_parent_table_key().value,
                        c->is_frozen(), c->hash());
        }
        std::printf("    schema %s %s cached-same %d\n", links.get_object_schema().name.c_str(),
                    embs.get_object_schema().name.c_str(), &links.get_object_schema() == &links.get_object_schema());
        report("validate b0", [&] { links.validate(bs[0]); });
        report("validate c1", [&] { links.validate(c1); });
        report("verify blank", [&] { blank.verify_attached(); });
        report("size blank", [&] { (void)blank.size(); });
        report("verify_in_transaction", [&] { links.verify_in_transaction(); });
        report("insert_collection outside", [&] { mixed.insert_collection(PathElement(0), CollectionType::List); });
        links.record_audit_read(bs[0]);
        links.record_audit_read(Mixed(ObjLink(tb->get_key(), bs[0].get_key())));
        links.record_audit_read(Mixed(1));

        // Copy, move and assignment.
        alloc_begin();
        ProbeColl cp(links);
        ProbeColl mv(std::move(cp));
        alloc_end("copy+move");
        std::printf("    cp: %s\n    mv: %s\n", cp.state().c_str(), mv.state().c_str());
        alloc_begin();
        cp = ints;
        std::printf("    cp=ints: %s size %zu\n", cp.state().c_str(), cp.size());
        cp = std::move(mv);
        std::printf("    cp=move: %s size %zu; mv: %s\n", cp.state().c_str(), cp.size(), mv.state().c_str());
        cp = cp;
        alloc_end("assign");

        // Results-backed calls.
        alloc_begin();
        {
            Results r = ints.as_results();
            std::printf("    as_results size %zu\n", r.size());
        }
        alloc_end("as_results");
        auto pm = [](const util::Optional<Mixed>& m) {
            return m ? m->to_string(100) : std::string("none");
        };
        std::printf("    ints max %s min %s avg %s sum %s\n", pm(ints.max()).c_str(), pm(ints.min()).c_str(),
                    pm(ints.average()).c_str(), ints.sum().to_string(100).c_str());
        std::printf("    links max x %s sum x %s\n", pm(links.max(cx)).c_str(), links.sum(cx).to_string(100).c_str());
        alloc_begin();
        {
            Results r = links.sort(SortDescriptor({{cx}}, {true}));
            std::string o;
            for (size_t i = 0; i < r.size(); ++i)
                o += std::to_string(r.get(i).get<Int>(cx)) + " ";
            std::printf("    sort desc x: %s\n", o.c_str());
            Results r2 = links.sort({{"name", false}, {"x", true}});
            o.clear();
            for (size_t i = 0; i < r2.size(); ++i)
                o += std::string(r2.get(i).get<String>(cn)) + " ";
            std::printf("    sort name: %s\n", o.c_str());
            Results r3 = ints.sort(SortDescriptor({{ColKey()}}, {false}));
            std::printf("    ints sorted size %zu first %s\n", r3.size(), r3.get_any(0).to_string(100).c_str());
            Results snap = links.snapshot();
            std::printf("    snapshot size %zu\n", snap.size());
        }
        alloc_end("sort+snapshot");

        // Nested collections.
        alloc_begin();
        {
            auto nl = mixed.get_list(PathElement(1));
            auto nd = mixed.get_dictionary(PathElement(2));
            std::printf("    nested list size %zu type %d dict size %zu\n", nl.size(), int(nl.get_type()), nd.size());
        }
        alloc_end("nested get");
        realm->begin_transaction();
        report("insert_collection", [&] { mixed.insert_collection(PathElement(0), CollectionType::List); });
        report("set_collection", [&] { mixed.set_collection(PathElement(3), CollectionType::Dictionary); });
        report("insert_collection bad", [&] { mixed.insert_collection(PathElement(99), CollectionType::List); });
        realm->commit_transaction();
        std::printf("    mixed size %zu\n", mixed.size());

        // Notifications: add, drop all callbacks, add again (replaced notifier).
        std::string log;
        auto cb = [&](const char* name) {
            return [&log, name](CollectionChangeSet c) {
                log += std::string("      ") + name + ": " + ln_changes(c) + "\n";
            };
        };
        alloc_begin();
        NotificationToken t1 = links.add_notification_callback(cb("links"));
        alloc_end("add callback");
        NotificationToken t2 = links.add_notification_callback(cb("links x"), KeyPathArray{{{tb->get_key(), cx}}});
        advance();
        realm->begin_transaction();
        bs[1].set(cx, 50);
        realm->commit_transaction();
        advance();
        std::printf("    run 1:\n%s", log.c_str());
        log.clear();
        t1 = {};
        t2 = {};
        std::printf("    notifier kept %d\n", links.has_notifier());
        alloc_begin();
        NotificationToken t3 = links.add_notification_callback(cb("links again"));
        alloc_end("re-add callback");
        advance();
        realm->begin_transaction();
        bs[2].set(cx, 60);
        realm->commit_transaction();
        advance();
        std::printf("    run 2:\n%s", log.c_str());
        report("add callback blank", [&] { blank.add_notification_callback(cb("blank")); });

        // Invalidation.
        realm->begin_transaction();
        a1.remove();
        realm->commit_transaction();
        std::printf("    after delete valid %d\n", links.is_valid());
        report("verify deleted", [&] { links.verify_attached(); });
        report("in_transaction deleted", [&] { links.verify_in_transaction(); });
        alloc_begin();
        t3 = {};
        alloc_end("token dropped");
        advance();
        realm->close();
        holder->close();
    }
    Realm::delete_files(cfg.path);
    rmdir(dir.c_str());
}

#include <realm/object-store/list.hpp>

static void os_list_checks()
{
    using namespace realm;
    std::printf("os_list:\n");
    char tmpl[] = "/tmp/rliXXXXXX";
    std::string dir = mkdtemp(tmpl);
    RealmConfig cfg;
    cfg.path = dir + "/li.realm";
    cfg.schema = Schema{
        {"A",
         {{"id", PropertyType::Int, Property::IsPrimary{true}},
          {"links", PropertyType::Object | PropertyType::Array, "B"},
          {"embs", PropertyType::Object | PropertyType::Array, "E"},
          {"ints", PropertyType::Int | PropertyType::Array},
          {"oints", PropertyType::Int | PropertyType::Array | PropertyType::Nullable},
          {"bools", PropertyType::Bool | PropertyType::Array},
          {"flts", PropertyType::Float | PropertyType::Array | PropertyType::Nullable},
          {"dbls", PropertyType::Double | PropertyType::Array},
          {"strs", PropertyType::String | PropertyType::Array | PropertyType::Nullable},
          {"nstrs", PropertyType::String | PropertyType::Array},
          {"bins", PropertyType::Data | PropertyType::Array},
          {"dates", PropertyType::Date | PropertyType::Array},
          {"oids", PropertyType::ObjectId | PropertyType::Array | PropertyType::Nullable},
          {"decs", PropertyType::Decimal | PropertyType::Array},
          {"uuids", PropertyType::UUID | PropertyType::Array | PropertyType::Nullable},
          {"mixeds", PropertyType::Mixed | PropertyType::Array | PropertyType::Nullable}}},
        {"B", {{"x", PropertyType::Int}, {"name", PropertyType::String}}},
        {"C", {{"z", PropertyType::Int}}},
        {"E", ObjectSchema::ObjectType::Embedded, {{"e", PropertyType::Int}}},
    };
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    auto report = [](const char* what, auto&& f) {
        try {
            f();
            std::printf("    %s: ok\n", what);
        }
        catch (const Exception& e) {
            std::printf("    %s: %s code %d [%s]\n", what, util::demangle(typeid(e).name()).c_str(), int(e.code()),
                        e.what());
        }
    };
    {
        auto realm = Realm::get_shared_realm(cfg);
        RealmConfig cfg2 = cfg;
        cfg2.scheduler = util::Scheduler::make_dummy();
        auto holder = Realm::get_shared_realm(cfg2);
        auto& group = realm->read_group();
        TableRef ta = group.get_table("class_A");
        TableRef tb = group.get_table("class_B");
        TableRef tc = group.get_table("class_C");
        ColKey cx = tb->get_column_key("x"), cn = tb->get_column_key("name");
        realm->begin_transaction();
        std::vector<Obj> bs;
        for (int i = 0; i < 5; ++i)
            bs.push_back(tb->create_object().set(cx, 10 - i).set(cn, std::string("n") + char('d' - i)));
        Obj c1 = tc->create_object();
        Obj a1 = ta->create_object_with_primary_key(1);
        Obj a2 = ta->create_object_with_primary_key(2);
        realm->commit_transaction();

        Object oa1(realm, a1);
        auto& os = *realm->schema().find("A");
        auto L = [&](const char* name) {
            return List(oa1, os.property_for_name(name));
        };
        List links = L("links"), embs = L("embs"), ints = L("ints"), oints = L("oints"), bools = L("bools"),
             flts = L("flts"), dbls = L("dbls"), strs = L("strs"), bins = L("bins"), dates = L("dates"),
             oids = L("oids"), decs = L("decs"), uuids = L("uuids"), mixeds = L("mixeds"), nstrs = L("nstrs");
        List blank;
        std::printf("    blank valid %d\n", blank.is_valid());

        report("add outside", [&] { ints.add<int64_t>(1); });
        report("blank get", [&] { (void)blank.get<int64_t>(0); });
        report("blank get_table", [&] { (void)blank.get_table(); });

        realm->begin_transaction();
        auto oid = [](int i) {
            char b[25];
            std::snprintf(b, sizeof b, "%024x", 0x1234567 * (i + 1));
            return ObjectId(StringData(b));
        };
        auto uid = [](int i) {
            UUID::UUIDBytes raw{};
            for (size_t k = 0; k < raw.size(); ++k)
                raw[k] = uint8_t(k * 17 + i);
            return UUID(raw);
        };
        alloc_begin();
        for (int i = 0; i < 6; ++i) {
            ints.add<int64_t>(i * 7 % 5 - 2);
            oints.add<util::Optional<int64_t>>(i % 3 ? util::Optional<int64_t>(i) : util::none);
            bools.add<bool>(i & 1);
            flts.add<util::Optional<float>>(i % 2 ? util::Optional<float>(i * 0.5f) : util::none);
            dbls.add<double>(i * 1.25);
            strs.add<StringData>(i == 3 ? StringData() : StringData(std::string(i + 1, char('a' + i))));
            bins.add<BinaryData>(BinaryData("binary", i % 4));
            dates.add<Timestamp>(Timestamp(i * 100, i));
            oids.add<util::Optional<ObjectId>>(i == 2 ? util::Optional<ObjectId>() : util::Optional<ObjectId>(oid(i)));
            decs.add<Decimal128>(Decimal128(i * 3 - 4));
            uuids.add<util::Optional<UUID>>(i == 4 ? util::Optional<UUID>() : util::Optional<UUID>(uid(i)));
            mixeds.add<Mixed>(i % 3 == 0 ? Mixed() : i % 3 == 1 ? Mixed(int64_t(i)) : Mixed(ObjLink(tb->get_key(), bs[i % 5].get_key())));
        }
        alloc_end("adds");
        alloc_begin();
        ints.insert<int64_t>(2, 99);
        ints.set<int64_t>(0, -5);
        oints.insert<util::Optional<int64_t>>(0, util::none);
        oints.set<util::Optional<int64_t>>(1, 42);
        bools.insert<bool>(1, true);
        bools.set<bool>(0, true);
        flts.insert<util::Optional<float>>(3, 2.5f);
        flts.set<util::Optional<float>>(0, util::none);
        dbls.insert<double>(0, -1.0);
        dbls.set<double>(2, 3.5);
        strs.insert<StringData>(1, "inserted");
        strs.set<StringData>(0, "set");
        bins.insert<BinaryData>(0, BinaryData("xy", 2));
        bins.set<BinaryData>(1, BinaryData("zzz", 3));
        dates.insert<Timestamp>(1, Timestamp(5, 5));
        dates.set<Timestamp>(0, Timestamp(7, 1));
        oids.insert<util::Optional<ObjectId>>(0, oid(9));
        oids.set<util::Optional<ObjectId>>(1, util::none);
        decs.insert<Decimal128>(0, Decimal128("1.5"));
        decs.set<Decimal128>(1, Decimal128(7));
        uuids.insert<util::Optional<UUID>>(0, uid(9));
        uuids.set<util::Optional<UUID>>(2, util::none);
        mixeds.insert<Mixed>(0, Mixed("str"));
        mixeds.set<Mixed>(1, Mixed(2.5));
        alloc_end("insert+set");
        nstrs.add<StringData>("x");
        report("set null nullable", [&] { strs.set<StringData>(0, StringData()); });
        report("set null non-nullable", [&] { nstrs.set<StringData>(0, StringData()); });
        report("add null non-nullable", [&] { nstrs.add<StringData>(StringData()); });
        report("insert oob", [&] { ints.insert<int64_t>(100, 1); });
        report("set oob", [&] { dbls.set<double>(100, 1); });

        // Links: Obj, ObjKey and the Mixed/any forms.
        alloc_begin();
        for (int i = 0; i < 3; ++i)
            links.add(bs[i]);
        links.insert(0, bs[3]);
        links.set(1, bs[4]);
        links.add<ObjKey>(bs[0].get_key());
        links.insert<ObjKey>(2, bs[1].get_key());
        links.set<ObjKey>(3, bs[2].get_key());
        alloc_end("link writes");
        report("add wrong table", [&] { links.add(c1); });
        report("insert wrong table", [&] { links.insert(0, c1); });
        report("set wrong table", [&] { links.set(0, c1); });
        report("add_embedded links", [&] { links.add_embedded(); });
        alloc_begin();
        Obj e0 = embs.add_embedded();
        e0.set("e", 1);
        embs.insert_embedded(0).set("e", 2);
        embs.set_embedded(1).set("e", 3);
        alloc_end("embedded");
        report("add existing embedded", [&] { embs.add<ObjKey>(e0.get_key()); });
        report("set existing embedded", [&] { embs.set<ObjKey>(0, e0.get_key()); });
        report("insert_embedded oob", [&] { embs.insert_embedded(10); });
        links.insert_any(0, Mixed(bs[2].get_key()));
        links.set_any(1, Mixed(bs[3].get_key()));
        ints.insert_any(0, Mixed(int64_t(123)));
        ints.set_any(1, Mixed(int64_t(321)));
        ints.move(0, 3);
        ints.swap(1, 4);
        ints.remove(2);
        dbls.remove_all();
        dbls.add<double>(8.0);
        report("move oob", [&] { ints.move(0, 99); });
        realm->commit_transaction();

        auto dump = [&](const char* name, List& l) {
            std::string o;
            for (size_t i = 0; i < l.size(); ++i)
                o += l.get_any(i).to_string(100) + " ";
            std::printf("    %s [%zu]: %s\n", name, l.size(), o.c_str());
        };
        for (auto* p : {&links, &embs, &ints, &oints, &bools, &flts, &dbls, &strs, &bins, &dates, &oids, &decs, &uuids,
                        &mixeds})
            dump(p->get_type() == PropertyType::Object ? "objs" : "list", *p);

        // Typed reads and finds.
        alloc_begin();
        std::printf("    get i %lld oi %s b %d f %s d %g\n", (long long)ints.get<int64_t>(0),
                    oints.get<util::Optional<int64_t>>(0) ? "set" : "none", bools.get<bool>(1),
                    flts.get<util::Optional<float>>(1) ? "set" : "none", dbls.get<double>(0));
        std::printf("    get s '%s' bin %zu t %lld oid %s dec %s uuid %s\n", std::string(strs.get<StringData>(2)).c_str(),
                    bins.get<BinaryData>(1).size(), (long long)dates.get<Timestamp>(0).get_seconds(),
                    oids.get<util::Optional<ObjectId>>(0)->to_string().c_str(), decs.get<Decimal128>(0).to_string().c_str(),
                    uuids.get<util::Optional<UUID>>(0)->to_string().c_str());
        std::printf("    get mixed %s key %lld obj x %lld\n", mixeds.get<Mixed>(1).to_string(100).c_str(),
                    (long long)links.get<ObjKey>(0).value, (long long)links.get<Obj>(1).get<Int>(cx));
        alloc_end("typed gets");
        std::printf("    find i %zu oi %zu b %zu f %zu d %zu s %zu snull %zu bin %zu t %zu\n", ints.find<int64_t>(321),
                    oints.find<util::Optional<int64_t>>(util::none), bools.find<bool>(false),
                    flts.find<util::Optional<float>>(2.5f), dbls.find<double>(8.0), strs.find<StringData>("inserted"),
                    strs.find<StringData>(StringData()), bins.find<BinaryData>(BinaryData("zzz", 3)),
                    dates.find<Timestamp>(Timestamp(5, 5)));
        std::printf("    find oid %zu dec %zu uuid %zu unull %zu mixed %zu mnull %zu key %zu obj %zu objc %zu\n",
                    oids.find<util::Optional<ObjectId>>(oid(9)), decs.find<Decimal128>(Decimal128(7)),
                    uuids.find<util::Optional<UUID>>(uid(9)), uuids.find<util::Optional<UUID>>(util::none),
                    mixeds.find<Mixed>(Mixed(2.5)), mixeds.find<Mixed>(Mixed()), links.find<ObjKey>(bs[1].get_key()),
                    links.find(bs[2]), links.find(bs[4]));
        std::printf("    find_any %zu %zu get_object %lld prim %d\n", ints.find_any(Mixed(int64_t(321))),
                    links.find_any(Mixed(bs[0].get_key())), (long long)links.get_object(0).get_key().value,
                    ints.get_object(0).is_valid());
        report("get oob", [&] { (void)ints.get<int64_t>(50); });
        report("get obj oob", [&] { (void)links.get<Obj>(50); });
        report("get key oob", [&] { (void)links.get<ObjKey>(50); });
        report("get mixed oob", [&] { (void)mixeds.get<Mixed>(50); });
        report("find obj wrong table", [&] { (void)links.find(c1); });
        report("get_table prim", [&] { (void)ints.get_table(); });
        report("find query prim", [&] { (void)ints.find(Query()); });

        // Queries.
        alloc_begin();
        {
            std::printf("    table %s query count %zu\n", links.get_table()->get_name().data(), links.get_query().count());
            size_t f1 = links.find(Query(tb->where().equal(cx, 8)));
            size_t f2 = links.find(Query(tb->where().equal(cx, 1000)));
            Results r = links.filter(tb->where().greater(cx, 7));
            std::string o;
            for (size_t i = 0; i < r.size(); ++i)
                o += std::to_string(r.get(i).get<Int>(cx)) + " ";
            std::printf("    find q %zu %zu filter: %s\n", f1, f2, o.c_str());
        }
        alloc_end("queries");

        // Comparison, hash, copies, freeze.
        List links2 = L("links");
        List a2links(realm, a2, ta->get_column_key("links"));
        std::printf("    eq %d %d %d hash-eq %d\n", links == links2, links == a2links, links == ints,
                    std::hash<List>()(links) == std::hash<List>()(links2));
        alloc_begin();
        {
            List cp(links);
            List mv(std::move(cp));
            cp = ints;
            mv = std::move(cp);
            std::printf("    cp valid %d mv size %zu\n", cp.is_valid(), mv.size());
            List cp2(links);
            List mv2(std::move(cp2));
            object_store::Collection* volatile base = &mv2; // keep the calls virtual
            std::printf("    virtual get_any %s find_any %zu\n", base->get_any(0).to_string(100).c_str(),
                        base->find_any(Mixed(bs[0].get_key())));
            report("copy outside", [&] { mv2.add(bs[0]); });
        }
        alloc_end("copy+move");
        {
            auto frozen = realm->freeze();
            List fl = links.freeze(frozen);
            std::printf("    frozen valid %d size %zu frozen %d\n", fl.is_valid(), fl.size(), fl.is_frozen());
            object_store::Collection* volatile fb = &fl;
            std::printf("    frozen virtual get_any %s\n", fb->get_any(0).to_string(100).c_str());
            report("frozen add", [&] { fl.add(bs[0]); });
            frozen->close();
        }

        // Deletes.
        realm->begin_transaction();
        alloc_begin();
        links.delete_at(0);
        ints.delete_at(0);
        embs.delete_all();
        strs.delete_all();
        alloc_end("deletes");
        std::printf("    after deletes links %zu b %zu ints %zu embs %zu strs %zu\n", links.size(), tb->size(),
                    ints.size(), embs.size(), strs.size());
        links.delete_all();
        std::printf("    delete_all links %zu b %zu\n", links.size(), tb->size());
        realm->commit_transaction();
        realm->close();
        holder->close();
    }
    Realm::delete_files(cfg.path);
    rmdir(dir.c_str());
}

// ---- object-store/dictionary.cpp (unit 120) ----
#include <realm/object-store/dictionary.hpp>

static std::string os_dict_keys(const std::vector<realm::Mixed>& v)
{
    std::string o = "[";
    for (auto& m : v)
        o += m.to_string(100) + " ";
    return o + "]";
}

static std::string os_dict_changes(const realm::DictionaryChangeSet& c)
{
    return "del " + os_dict_keys(c.deletions) + " ins " + os_dict_keys(c.insertions) + " mod " +
           os_dict_keys(c.modifications) + " root " + std::to_string(c.collection_root_was_deleted) + " cleared " +
           std::to_string(c.collection_was_cleared);
}

static void os_dictionary_checks()
{
    using namespace realm;
    std::printf("os_dictionary:\n");
    char tmpl[] = "/tmp/rdiXXXXXX";
    std::string dir = mkdtemp(tmpl);
    RealmConfig cfg;
    cfg.path = dir + "/di.realm";
    cfg.schema = Schema{
        {"A",
         {{"id", PropertyType::Int, Property::IsPrimary{true}},
          {"ints", PropertyType::Int | PropertyType::Dictionary | PropertyType::Nullable},
          {"strs", PropertyType::String | PropertyType::Dictionary | PropertyType::Nullable},
          {"links", PropertyType::Object | PropertyType::Dictionary | PropertyType::Nullable, "B"},
          {"embs", PropertyType::Object | PropertyType::Dictionary | PropertyType::Nullable, "E"},
          {"mixeds", PropertyType::Mixed | PropertyType::Dictionary | PropertyType::Nullable}}},
        {"B", {{"x", PropertyType::Int}}},
        {"E", ObjectSchema::ObjectType::Embedded, {{"e", PropertyType::Int}}},
    };
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    auto report = [](const char* what, auto&& f) {
        try {
            f();
            std::printf("    %s: ok\n", what);
        }
        catch (const Exception& e) {
            std::printf("    %s: %s code %d [%s]\n", what, util::demangle(typeid(e).name()).c_str(), int(e.code()),
                        e.what());
        }
    };
    {
        auto realm = Realm::get_shared_realm(cfg);
        RealmConfig cfg2 = cfg;
        cfg2.scheduler = util::Scheduler::make_dummy();
        auto holder = Realm::get_shared_realm(cfg2);
        auto coord = _impl::RealmCoordinator::get_coordinator(cfg.path);
        auto advance = [&] {
            coord->on_change();
            realm->notify();
        };
        auto& group = realm->read_group();
        TableRef ta = group.get_table("class_A");
        TableRef tb = group.get_table("class_B");
        ColKey cx = tb->get_column_key("x");
        realm->begin_transaction();
        std::vector<Obj> bs;
        for (int i = 0; i < 4; ++i)
            bs.push_back(tb->create_object().set(cx, 10 + i));
        Obj a1 = ta->create_object_with_primary_key(1);
        Obj a2 = ta->create_object_with_primary_key(2);
        realm->commit_transaction();

        Object oa1(realm, a1);
        auto& os = *realm->schema().find("A");
        auto D = [&](const char* name) {
            return object_store::Dictionary(oa1, os.property_for_name(name));
        };
        object_store::Dictionary ints = D("ints"), strs = D("strs"), links = D("links"), embs = D("embs"),
                                 mixeds = D("mixeds");
        object_store::Dictionary blank;
        std::printf("    blank valid %d type %d\n", blank.is_valid(), int(blank.get_type()));
        report("insert outside", [&] { ints.insert("a", int64_t(1)); });
        report("erase outside", [&] { ints.erase("a"); });
        report("try_erase outside", [&] { (void)ints.try_erase("a"); });
        report("remove_all outside", [&] { ints.remove_all(); });
        report("blank get_pair", [&] { (void)blank.get_pair(0); });
        report("blank get_any", [&] { (void)blank.get_any(0); });
        report("blank get_keys", [&] { (void)blank.get_keys(); });

        realm->begin_transaction();
        alloc_begin();
        for (int i = 0; i < 6; ++i) {
            std::string k(1, char('f' - i));
            auto r = ints.insert_any(k, i % 3 ? Mixed(int64_t(i * 7 - 9)) : Mixed());
            std::printf("    insert_any %s -> %zu %d\n", k.c_str(), r.first, r.second);
            strs.insert(k + k, StringData(std::string(i + 1, char('p' + i))));
            mixeds.insert_any(k, i & 1 ? Mixed(i * 0.5) : Mixed("m" + k));
        }
        auto again = ints.insert_any("c", Mixed(int64_t(77)));
        std::printf("    insert_any again -> %zu %d\n", again.first, again.second);
        alloc_end("inserts");
        alloc_begin();
        for (int i = 0; i < 4; ++i)
            links.insert(std::string("l") + char('0' + 3 - i), bs[i]);
        Obj e1 = embs.insert_embedded("emb1");
        e1.set("e", 5);
        embs.insert_embedded("emb0").set("e", 6);
        alloc_end("links+embedded");
        report("insert_embedded links", [&] { links.insert_embedded("bad"); });
        alloc_begin();
        ints.erase("a");
        std::printf("    try_erase %d %d\n", ints.try_erase("b"), ints.try_erase("zz"));
        alloc_end("erases");
        report("erase missing", [&] { ints.erase("missing"); });
        realm->commit_transaction();

        auto dump = [&](const char* name, object_store::Dictionary& d) {
            std::string o;
            for (size_t i = 0; i < d.size(); ++i) {
                auto p = d.get_pair(i);
                o += std::string(p.first) + "=" + p.second.to_string(100) + " ";
            }
            std::printf("    %s [%zu]: %s\n", name, d.size(), o.c_str());
        };
        alloc_begin();
        dump("ints", ints);
        dump("strs", strs);
        dump("links", links);
        dump("mixeds", mixeds);
        alloc_end("get_pair");
        alloc_begin();
        std::printf("    get_any c %s idx %s contains %d %d find_any %zu %zu\n", ints.get_any("c").to_string(100).c_str(),
                    ints.get_any(1).to_string(100).c_str(), ints.contains("d"), ints.contains("zz"),
                    ints.find_any(Mixed(int64_t(77))), ints.find_any(Mixed(int64_t(1000))));
        auto tg = ints.try_get_any("d");
        auto tm = ints.try_get_any("zz");
        std::printf("    try_get_any %s %d\n", tg ? tg->to_string(100).c_str() : "none", bool(tm));
        std::printf("    get_object %lld x %lld\n", (long long)links.get_object("l2").get_key().value,
                    (long long)links.get_object("l1").get<Int>(cx));
        std::printf("    get<Obj> %lld\n", (long long)links.get<Obj>("l0").get_key().value);
        std::printf("    get<Int> %lld get<String> %s\n", (long long)*ints.get<util::Optional<Int>>("c"),
                    std::string(strs.get<StringData>("ee")).c_str());
        alloc_end("gets");
        report("get_any missing", [&] { (void)ints.get_any("missing"); });
        report("get_any oob", [&] { (void)ints.get_any(99); });
        report("get_pair oob", [&] { (void)ints.get_pair(99); });
        report("get_object missing", [&] { (void)links.get_object("missing"); });
        {
            std::string o;
            for (auto it = ints.begin(); it != ints.end(); ++it)
                o += (*it).first.to_string(100) + ":" + (*it).second.to_string(100) + " ";
            std::printf("    iterate: %s\n", o.c_str());
        }

        // Keys and values as Results.
        alloc_begin();
        {
            Results keys = ints.get_keys();
            Results vals = ints.get_values();
            std::string o;
            for (size_t i = 0; i < keys.size(); ++i)
                o += keys.get_any(i).to_string(100) + " ";
            std::printf("    keys [%zu]: %s type %d\n", keys.size(), o.c_str(), int(keys.get_type()));
            o.clear();
            for (size_t i = 0; i < vals.size(); ++i)
                o += vals.get_any(i).to_string(100) + " ";
            std::printf("    values [%zu]: %s\n", vals.size(), o.c_str());
            std::printf("    keys index_of %zu %zu\n", keys.index_of(StringData("d")), keys.index_of(StringData("zz")));
            Results sk = keys.sort({{"self", false}});
            o.clear();
            for (size_t i = 0; i < sk.size(); ++i)
                o += sk.get_any(i).to_string(100) + " ";
            std::printf("    keys sorted desc: %s\n", o.c_str());
            Results dk = keys.distinct({"self"});
            std::printf("    keys distinct %zu\n", dk.size());
            Results snap = ints.snapshot();
            std::printf("    snapshot %zu\n", snap.size());
            Results ksnap = keys.snapshot();
            std::printf("    keys snapshot %zu %s\n", ksnap.size(), ksnap.get_any(3).to_string(100).c_str());
        }
        alloc_end("get_keys");
        {
            // The adapter's aggregates terminate; the report's length (and so
            // its buffer) depends on the backtrace, so it stays out of the log.
            Results keys = ints.get_keys();
            report_terminate_full("    keys min", [&] { (void)keys.min(); });
            report_terminate_full("    keys max", [&] { (void)keys.max(); });
            report_terminate_full("    keys sum", [&] { (void)keys.sum(); });
        }
        {
            Results lkeys = links.get_keys();
            std::string o;
            for (size_t i = 0; i < lkeys.size(); ++i)
                o += std::string(lkeys.get<StringData>(i)) + " ";
            std::printf("    link keys %s\n", o.c_str());
        }

        // Comparison, copies, freeze.
        object_store::Dictionary ints2 = D("ints");
        object_store::Dictionary a2ints(realm, a2, ta->get_column_key("ints"));
        std::printf("    eq %d %d %d ne %d %d\n", ints == ints2, ints == a2ints, ints == strs, ints != ints2,
                    ints != a2ints);
        alloc_begin();
        {
            object_store::Dictionary cp(ints);
            object_store::Dictionary mv(std::move(cp));
            std::printf("    mv size %zu\n", mv.size());
            object_store::Collection* volatile base = &mv;
            std::printf("    virtual get_any %s find_any %zu\n", base->get_any(0).to_string(100).c_str(),
                        base->find_any(Mixed(int64_t(77))));
        }
        alloc_end("copy+move");
        {
            auto frozen = realm->freeze();
            object_store::Dictionary fd = ints.freeze(frozen);
            std::printf("    frozen valid %d size %zu frozen %d\n", fd.is_valid(), fd.size(), fd.is_frozen());
            Results fk = fd.get_keys();
            std::printf("    frozen keys %zu\n", fk.size());
            Results fk2 = ints.get_keys().freeze(frozen);
            std::printf("    frozen keys results %zu %s\n", fk2.size(), fk2.get_any(0).to_string(100).c_str());
            report("frozen insert", [&] { fd.insert("q", int64_t(1)); });
            frozen->close();
        }

        // Key-based notifications.
        std::string log;
        std::vector<DictionaryChangeSet> kept;
        alloc_begin();
        NotificationToken t1 = ints.add_key_based_notification_callback([&](DictionaryChangeSet c) {
            log += "      ints: " + os_dict_changes(c) + "\n";
            DictionaryChangeSet copy(c);
            DictionaryChangeSet assigned;
            assigned.insertions.push_back(Mixed(int64_t(1)));
            assigned = copy;
            assigned = assigned;
            kept.push_back(assigned);
        });
        alloc_end("add key callback");
        NotificationToken t2 = mixeds.add_key_based_notification_callback(
            [&](DictionaryChangeSet c) {
                log += "      mixeds: " + os_dict_changes(c) + "\n";
            },
            KeyPathArray{});
        advance();
        realm->begin_transaction();
        ints.insert("new", int64_t(5));
        ints.insert("c", int64_t(8));
        ints.erase("d");
        mixeds.insert("f", Mixed(1.5));
        realm->commit_transaction();
        alloc_begin();
        advance();
        alloc_end("deliver 1");
        std::printf("    run 1:\n%s", log.c_str());
        log.clear();
        realm->begin_transaction();
        ints.remove_all();
        realm->commit_transaction();
        advance();
        std::printf("    run 2:\n%s", log.c_str());
        log.clear();
        std::printf("    kept %zu last %s\n", kept.size(), kept.empty() ? "-" : os_dict_changes(kept.back()).c_str());

        realm->begin_transaction();
        a1.remove();
        realm->commit_transaction();
        advance();
        std::printf("    run 3 (root deleted):\n%s", log.c_str());
        std::printf("    after delete valid %d\n", ints.is_valid());
        alloc_begin();
        t1 = {};
        t2 = {};
        kept.clear();
        alloc_end("tokens dropped");
        advance();
        realm->close();
        holder->close();
    }
    Realm::delete_files(cfg.path);
    rmdir(dir.c_str());
}

// ---- object-store/set.cpp (unit 122) -------------------------------------------
static void os_set_checks()
{
    using namespace realm;
    using OSet = object_store::Set;
    std::printf("os_set:\n");
    char tmpl[] = "/tmp/rseXXXXXX";
    std::string dir = mkdtemp(tmpl);
    RealmConfig cfg;
    cfg.path = dir + "/se.realm";
    cfg.schema = Schema{
        {"A",
         {{"id", PropertyType::Int, Property::IsPrimary{true}},
          {"links", PropertyType::Object | PropertyType::Set, "B"},
          {"links2", PropertyType::Object | PropertyType::Set, "B"},
          {"ints", PropertyType::Int | PropertyType::Set},
          {"ints2", PropertyType::Int | PropertyType::Set},
          {"oints", PropertyType::Int | PropertyType::Set | PropertyType::Nullable},
          {"bools", PropertyType::Bool | PropertyType::Set},
          {"obools", PropertyType::Bool | PropertyType::Set | PropertyType::Nullable},
          {"flts", PropertyType::Float | PropertyType::Set},
          {"oflts", PropertyType::Float | PropertyType::Set | PropertyType::Nullable},
          {"dbls", PropertyType::Double | PropertyType::Set},
          {"odbls", PropertyType::Double | PropertyType::Set | PropertyType::Nullable},
          {"strs", PropertyType::String | PropertyType::Set | PropertyType::Nullable},
          {"bins", PropertyType::Data | PropertyType::Set},
          {"dates", PropertyType::Date | PropertyType::Set},
          {"oids", PropertyType::ObjectId | PropertyType::Set},
          {"ooids", PropertyType::ObjectId | PropertyType::Set | PropertyType::Nullable},
          {"decs", PropertyType::Decimal | PropertyType::Set},
          {"uuids", PropertyType::UUID | PropertyType::Set},
          {"ouuids", PropertyType::UUID | PropertyType::Set | PropertyType::Nullable},
          {"mixeds", PropertyType::Mixed | PropertyType::Set | PropertyType::Nullable}}},
        {"B", {{"x", PropertyType::Int}, {"name", PropertyType::String}}},
        {"C", {{"z", PropertyType::Int}}},
    };
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    auto report = [](const char* what, auto&& f) {
        try {
            f();
            std::printf("    %s: ok\n", what);
        }
        catch (const Exception& e) {
            std::printf("    %s: %s code %d [%s]\n", what, util::demangle(typeid(e).name()).c_str(), int(e.code()),
                        e.what());
        }
    };
    auto pr = [](const char* what, std::pair<size_t, bool> p) {
        std::printf("    %s %zu %d\n", what, p.first, int(p.second));
    };
    {
        auto realm = Realm::get_shared_realm(cfg);
        RealmConfig cfg2 = cfg;
        cfg2.scheduler = util::Scheduler::make_dummy();
        auto holder = Realm::get_shared_realm(cfg2);
        auto& group = realm->read_group();
        TableRef ta = group.get_table("class_A");
        TableRef tb = group.get_table("class_B");
        TableRef tc = group.get_table("class_C");
        ColKey cx = tb->get_column_key("x"), cn = tb->get_column_key("name");
        realm->begin_transaction();
        std::vector<Obj> bs;
        for (int i = 0; i < 6; ++i)
            bs.push_back(tb->create_object().set(cx, 10 - i).set(cn, std::string("n") + char('f' - i)));
        Obj c1 = tc->create_object();
        Obj a1 = ta->create_object_with_primary_key(1);
        Obj a2 = ta->create_object_with_primary_key(2);
        realm->commit_transaction();

        Object oa1(realm, a1);
        auto& os = *realm->schema().find("A");
        auto S = [&](const char* name) {
            return OSet(oa1, os.property_for_name(name));
        };
        OSet links = S("links"), links2 = S("links2"), ints = S("ints"), ints2 = S("ints2"), oints = S("oints"),
             bools = S("bools"), obools = S("obools"), flts = S("flts"), oflts = S("oflts"), dbls = S("dbls"),
             odbls = S("odbls"), strs = S("strs"), bins = S("bins"), dates = S("dates"), oids = S("oids"),
             ooids = S("ooids"), decs = S("decs"), uuids = S("uuids"), ouuids = S("ouuids"), mixeds = S("mixeds");
        OSet blank;
        std::printf("    blank valid %d type %d\n", blank.is_valid(), int(blank.get_type()));

        report("insert outside", [&] { ints.insert<int64_t>(1); });
        report("remove outside", [&] { ints.remove<int64_t>(1); });
        report("insert_any outside", [&] { ints.insert_any(Mixed(int64_t(1))); });
        report("remove_all outside", [&] { ints.remove_all(); });
        report("delete_all outside", [&] { links.delete_all(); });
        report("blank get_table", [&] { (void)blank.get_table(); });
        report("blank find", [&] { (void)blank.find<int64_t>(1); });
        report("blank get_any", [&] { (void)blank.get_any(0); });
        report("blank find_any", [&] { (void)blank.find_any(Mixed()); });
        report("blank filter", [&] { (void)blank.filter(Query()); });

        realm->begin_transaction();
        auto oid = [](int i) {
            char b[25];
            std::snprintf(b, sizeof b, "%024x", 0x1234567 * (i + 1));
            return ObjectId(StringData(b));
        };
        auto uid = [](int i) {
            UUID::UUIDBytes raw{};
            for (size_t k = 0; k < raw.size(); ++k)
                raw[k] = uint8_t(k * 17 + i);
            return UUID(raw);
        };
        std::string ins;
        auto rec = [&](std::pair<size_t, bool> p) {
            ins += std::to_string(p.first) + (p.second ? "+" : "=") + " ";
        };
        alloc_begin();
        for (int i = 0; i < 6; ++i) {
            rec(ints.insert<int64_t>(i * 7 % 5 - 2));
            rec(ints.insert<int>(i % 4));
            rec(oints.insert<util::Optional<int64_t>>(i % 3 ? util::Optional<int64_t>(i % 4) : util::none));
            rec(bools.insert<bool>(i & 1));
            rec(obools.insert<util::Optional<bool>>(i % 3 == 0 ? util::Optional<bool>() : util::Optional<bool>(i & 1)));
            rec(flts.insert<float>(i * 0.5f));
            rec(oflts.insert<util::Optional<float>>(i % 2 ? util::Optional<float>(i * 0.5f) : util::none));
            rec(dbls.insert<double>(i % 4 * 1.25));
            rec(odbls.insert<util::Optional<double>>(i % 2 ? util::Optional<double>(-i * 1.5) : util::none));
            rec(strs.insert<StringData>(i == 3 ? StringData() : StringData(std::string(i % 4 + 1, char('a' + i)))));
            rec(bins.insert<BinaryData>(BinaryData("binary", i % 4)));
            rec(dates.insert<Timestamp>(Timestamp(i % 3 * 100, i % 3)));
            rec(oids.insert<ObjectId>(oid(i % 4)));
            rec(ooids.insert<util::Optional<ObjectId>>(i == 2 ? util::Optional<ObjectId>() : util::Optional<ObjectId>(oid(i))));
            rec(decs.insert<Decimal128>(Decimal128(i % 3 * 3 - 4)));
            rec(uuids.insert<UUID>(uid(i % 5)));
            rec(ouuids.insert<util::Optional<UUID>>(i == 4 ? util::Optional<UUID>() : util::Optional<UUID>(uid(i))));
            rec(mixeds.insert<Mixed>(i % 3 == 0 ? Mixed() : i % 3 == 1 ? Mixed(int64_t(i)) : Mixed(ObjLink(tb->get_key(), bs[i % 5].get_key()))));
            rec(ints2.insert<int64_t>(i % 3));
        }
        alloc_end("inserts");
        std::printf("    inserts: %s\n", ins.c_str());
        report("insert null non-nullable", [&] { bins.insert<BinaryData>(BinaryData()); });
        report("insert null string ok", [&] { strs.insert<StringData>(StringData()); });

        // Links: Obj, ObjKey, any.
        alloc_begin();
        pr("lk obj", links.insert(bs[0]));
        pr("lk obj again", links.insert(bs[0]));
        pr("lk key", links.insert<ObjKey>(bs[3].get_key()));
        pr("lk key again", links.insert<ObjKey>(bs[3].get_key()));
        pr("lk any", links.insert_any(Mixed(bs[1].get_key())));
        pr("lk obj2", links.insert(bs[4]));
        pr("lk2 a", links2.insert(bs[1]));
        pr("lk2 b", links2.insert(bs[2]));
        alloc_end("link inserts");
        report("insert wrong table", [&] { links.insert(c1); });
        report("remove wrong table", [&] { links.remove(c1); });

        // Removes.
        alloc_begin();
        pr("rm i", ints.remove<int64_t>(-2));
        pr("rm i miss", ints.remove<int64_t>(1000));
        pr("rm int", ints.remove<int>(3));
        pr("rm oi null", oints.remove<util::Optional<int64_t>>(util::none));
        pr("rm b", bools.remove<bool>(true));
        pr("rm ob", obools.remove<util::Optional<bool>>(util::none));
        pr("rm f", flts.remove<float>(1.0f));
        pr("rm of", oflts.remove<util::Optional<float>>(0.5f));
        pr("rm d", dbls.remove<double>(2.5));
        pr("rm od", odbls.remove<util::Optional<double>>(util::none));
        pr("rm s", strs.remove<StringData>(StringData()));
        pr("rm bin", bins.remove<BinaryData>(BinaryData("bi", 2)));
        pr("rm t", dates.remove<Timestamp>(Timestamp(100, 1)));
        pr("rm oid", oids.remove<ObjectId>(oid(1)));
        pr("rm ooid", ooids.remove<util::Optional<ObjectId>>(util::none));
        pr("rm dec", decs.remove<Decimal128>(Decimal128(-1)));
        pr("rm uuid", uuids.remove<UUID>(uid(2)));
        pr("rm ouuid", ouuids.remove<util::Optional<UUID>>(uid(0)));
        pr("rm mixed", mixeds.remove<Mixed>(Mixed()));
        pr("rm any", ints.remove_any(Mixed(int64_t(0))));
        pr("rm lk obj", links.remove(bs[0]));
        pr("rm lk obj miss", links.remove(bs[5]));
        pr("rm lk key", links.remove<ObjKey>(bs[3].get_key()));
        pr("rm lk any", links.remove_any(Mixed(bs[1].get_key())));
        pr("lk re", links.insert(bs[2]));
        pr("lk re2", links.insert<ObjKey>(bs[1].get_key()));
        alloc_end("removes");

        pr("ins int neg", ints.insert<int>(-7));
        std::printf("    find int neg %zu\n", ints.find<int>(-7));
        pr("rm int neg", ints.remove<int>(-7));
        // An unresolved link: invalidate bs[5]'s key while linked.
        pr("lk tomb", links.insert(bs[5]));
        bs[5].invalidate();
        std::printf("    after tomb size %zu\n", links.size());
        {
            // Inserting an unresolved key is refused by core Set<ObjKey>::insert.
            // bs[5] was linked when invalidated, so its key is a tombstone.
            ObjKey tomb = bs[5].get_key();
            check(tomb.is_unresolved(), "os_set tombstone key is unresolved");
            report("lk ins unres", [&] { links.insert<ObjKey>(tomb); });
            std::printf("    tomb get0 %lld\n", (long long)links.get<ObjKey>(0).value);
            report("get key at size", [&] { (void)links.get<ObjKey>(links.size()); });
            report("get key below size", [&] { (void)links.get<ObjKey>(links.size() - 1); });
        }
        realm->commit_transaction();

        auto dump = [&](const char* name, OSet& s) {
            std::string o;
            for (size_t i = 0; i < s.size(); ++i)
                o += s.get_any(i).to_string(100) + " ";
            std::printf("    %s [%zu]: %s\n", name, s.size(), o.c_str());
        };
        for (auto* p : {&links, &links2, &ints, &ints2, &oints, &bools, &obools, &flts, &oflts, &dbls, &odbls, &strs,
                        &bins, &dates, &oids, &ooids, &decs, &uuids, &ouuids, &mixeds})
            dump(p->get_type() == PropertyType::Object ? "objs" : "set", *p);

        // Typed reads and finds.
        alloc_begin();
        std::printf("    get i %lld oi %s b %d ob %s f %g of %s d %g od %s\n", (long long)ints.get<int64_t>(0),
                    oints.get<util::Optional<int64_t>>(0) ? "set" : "none", bools.get<bool>(0),
                    obools.get<util::Optional<bool>>(0) ? "set" : "none", flts.get<float>(1),
                    oflts.get<util::Optional<float>>(0) ? "set" : "none", dbls.get<double>(1),
                    odbls.get<util::Optional<double>>(0) ? "set" : "none");
        std::printf("    get s '%s' bin %zu t %lld oid %s ooid %s dec %s uuid %s ouuid %s\n",
                    std::string(strs.get<StringData>(1)).c_str(), bins.get<BinaryData>(1).size(),
                    (long long)dates.get<Timestamp>(1).get_seconds(), oids.get<ObjectId>(0).to_string().c_str(),
                    ooids.get<util::Optional<ObjectId>>(0) ? "set" : "none", decs.get<Decimal128>(0).to_string().c_str(),
                    uuids.get<UUID>(0).to_string().c_str(), ouuids.get<util::Optional<UUID>>(0) ? "set" : "none");
        std::printf("    get mixed %s key %lld obj x %lld\n", mixeds.get<Mixed>(0).to_string(100).c_str(),
                    (long long)links.get<ObjKey>(0).value, (long long)links.get<Obj>(1).get<Int>(cx));
        alloc_end("typed gets");
        std::printf("    find i %zu int %zu oi %zu b %zu ob %zu f %zu of %zu d %zu od %zu s %zu snull %zu\n",
                    ints.find<int64_t>(2), ints.find<int>(1), oints.find<util::Optional<int64_t>>(2),
                    bools.find<bool>(false), obools.find<util::Optional<bool>>(true), flts.find<float>(2.5f),
                    oflts.find<util::Optional<float>>(util::none), dbls.find<double>(1.25),
                    odbls.find<util::Optional<double>>(-1.5), strs.find<StringData>("bb"),
                    strs.find<StringData>(StringData()));
        std::printf("    find bin %zu t %zu oid %zu ooid %zu dec %zu uuid %zu ouuid %zu mixed %zu mmiss %zu\n",
                    bins.find<BinaryData>(BinaryData("bin", 3)), dates.find<Timestamp>(Timestamp(200, 2)),
                    oids.find<ObjectId>(oid(3)), ooids.find<util::Optional<ObjectId>>(oid(4)),
                    decs.find<Decimal128>(Decimal128(2)), uuids.find<UUID>(uid(4)),
                    ouuids.find<util::Optional<UUID>>(util::none), mixeds.find<Mixed>(Mixed(int64_t(4))),
                    mixeds.find<Mixed>(Mixed("nope")));
        std::printf("    find key %zu kmiss %zu obj %zu omiss %zu unres %zu any %zu %zu\n",
                    links.find<ObjKey>(bs[1].get_key()), links.find<ObjKey>(bs[0].get_key()), links.find(bs[2]),
                    links.find(bs[0]), links.find<ObjKey>(ObjKey(-5)), ints.find_any(Mixed(int64_t(2))),
                    links.find_any(Mixed(bs[4].get_key())));
        report("get oob", [&] { (void)ints.get<int64_t>(50); });
        report("get obj oob", [&] { (void)links.get<Obj>(50); });
        report("get key oob", [&] { (void)links.get<ObjKey>(50); });
        report("get mixed oob", [&] { (void)mixeds.get<Mixed>(50); });
        report("get_any oob", [&] { (void)ints.get_any(50); });
        report("find obj wrong table", [&] { (void)links.find(c1); });
        report("get_table prim", [&] { (void)ints.get_table(); });
        report("get_query prim", [&] { (void)ints.get_query(); });
        report("find query prim", [&] { (void)ints.find(Query()); });

        // Queries.
        alloc_begin();
        {
            std::printf("    table %s query count %zu\n", links.get_table()->get_name().data(), links.get_query().count());
            size_t f1 = links.find(Query(tb->where().equal(cx, 8)));
            size_t f2 = links.find(Query(tb->where().equal(cx, 1000)));
            size_t f3 = links.find(Query(tb->where().equal(cx, 10)));
            Results r = links.filter(tb->where().greater(cx, 6));
            std::string o;
            for (size_t i = 0; i < r.size(); ++i)
                o += std::to_string(r.get(i).get<Int>(cx)) + " ";
            std::printf("    find q %zu %zu %zu filter: %s\n", f1, f2, f3, o.c_str());
            report("prim filter", [&] { (void)ints.filter(Query()); });
        }
        alloc_end("queries");

        // Set algebra.
        std::printf("    alg sub %d ssub %d sup %d ssup %d inter %d eq %d\n", ints2.is_subset_of(ints),
                    ints2.is_strict_subset_of(ints), ints.is_superset_of(ints2), ints.is_strict_superset_of(ints2),
                    ints.intersects(ints2), ints.set_equals(ints2));
        std::printf("    alg links sub %d inter %d eq %d\n", links2.is_subset_of(links), links.intersects(links2),
                    links.set_equals(links));
        realm->begin_transaction();
        alloc_begin();
        {
            OSet t1 = S("ints"), t2 = S("ints2");
            t1.assign_union(t2);
            dump("union", t1);
            t1.assign_intersection(t2);
            dump("inter", t1);
            t1.insert<int64_t>(77);
            t1.assign_difference(t2);
            dump("diff", t1);
            t1.insert<int64_t>(1);
            t1.assign_symmetric_difference(t2);
            dump("symdiff", t1);
            links.assign_union(links2);
            dump("lk union", links);
        }
        alloc_end("algebra");
        realm->commit_transaction();

        // Comparison, hash, copies, freeze.
        OSet links3 = S("links");
        OSet a2links(realm, a2, ta->get_column_key("links"));
        std::printf("    eq %d %d %d %d hash-eq %d\n", links == links3, links == a2links, links == ints,
                    links == links2, std::hash<OSet>()(links) == std::hash<OSet>()(links3));
        alloc_begin();
        {
            OSet cp(links);
            OSet mv(std::move(cp));
            cp = ints;
            mv = std::move(cp);
            std::printf("    cp valid %d mv size %zu\n", cp.is_valid(), mv.size());
            OSet cp2(links);
            OSet mv2(std::move(cp2));
            object_store::Collection* volatile base = &mv2; // keep the calls virtual
            std::printf("    virtual get_any %s find_any %zu\n", base->get_any(0).to_string(100).c_str(),
                        base->find_any(Mixed(bs[2].get_key())));
            report("copy outside", [&] { mv2.insert(bs[0]); });
        }
        alloc_end("copy+move");
        {
            auto frozen = realm->freeze();
            OSet fl = links.freeze(frozen);
            OSet fi = ints.freeze(frozen);
            std::printf("    frozen valid %d size %zu frozen %d ints %zu\n", fl.is_valid(), fl.size(), fl.is_frozen(),
                        fi.size());
            object_store::Collection* volatile fb = &fl;
            std::printf("    frozen virtual get_any %s\n", fb->get_any(0).to_string(100).c_str());
            report("frozen insert", [&] { fl.insert(bs[0]); });
            frozen->close();
        }

        // Deletes.
        realm->begin_transaction();
        alloc_begin();
        strs.remove_all();
        ints.delete_all();
        links2.remove_all();
        alloc_end("clears");
        std::printf("    after clears strs %zu ints %zu links2 %zu b %zu\n", strs.size(), ints.size(), links2.size(),
                    tb->size());
        alloc_begin();
        links.delete_all();
        alloc_end("delete_all links");
        std::printf("    delete_all links %zu b %zu\n", links.size(), tb->size());
        realm->commit_transaction();
        realm->close();
        holder->close();
    }
    Realm::delete_files(cfg.path);
    rmdir(dir.c_str());
}

// ---- object-store/impl/results_notifier.cpp ---------------------------------
struct RnRecorder : realm::util::Logger {
    std::string created;
    int ran = 0;
    void do_log(const realm::util::LogCategory&, Level, const std::string& msg) override
    {
        auto p = msg.find("Creating ");
        if (p != std::string::npos && msg.find("ResultsNotifier", p) != std::string::npos)
            created += "      [" + msg.substr(p) + "]\n";
        else if (msg.find("ResultsNotifier") != std::string::npos && msg.find(" ran in ") != std::string::npos)
            ++ran;
    }
};

static std::string rn_indexes(const realm::IndexSet& s)
{
    std::string r = "{";
    for (auto i : s.as_indexes())
        r += std::to_string(i) + " ";
    return r + "}";
}

static std::string rn_changes(const realm::CollectionChangeSet& c)
{
    std::string s = "del " + rn_indexes(c.deletions) + " ins " + rn_indexes(c.insertions) + " mod " +
                    rn_indexes(c.modifications) + " new " + rn_indexes(c.modifications_new) + " moves [";
    for (auto& m : c.moves)
        s += std::to_string(m.from) + ">" + std::to_string(m.to) + " ";
    s += "]";
    if (c.collection_root_was_deleted)
        s += " root-deleted";
    if (c.collection_was_cleared)
        s += " cleared";
    return s;
}

static void results_notifier_checks()
{
    using namespace realm;
    std::printf("results_notifier:\n");
    char tmpl[] = "/tmp/rrnXXXXXX";
    std::string dir = mkdtemp(tmpl);
    auto old_level = util::LogCategory::notification.get_default_level_threshold();
    auto orig_logger = util::Logger::get_default_logger();
    auto rec = std::make_shared<RnRecorder>();
    util::Logger::set_default_logger(rec);

    RealmConfig cfg;
    cfg.path = dir + "/rn.realm";
    cfg.schema = Schema{
        {"A",
         {{"id", PropertyType::Int, Property::IsPrimary{true}},
          {"v", PropertyType::Int},
          {"s", PropertyType::String},
          {"ints", PropertyType::Int | PropertyType::Array}}},
        {"B", {{"x", PropertyType::Int}}},
        {"C", {{"m", PropertyType::Mixed | PropertyType::Nullable | PropertyType::Array}}},
    };
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    {
        auto realm = Realm::get_shared_realm(cfg);
        RealmConfig cfg2 = cfg;
        cfg2.scheduler = util::Scheduler::make_dummy();
        auto holder = Realm::get_shared_realm(cfg2);
        auto coord = _impl::RealmCoordinator::get_coordinator(cfg.path);
        auto advance = [&] {
            coord->on_change();
            realm->notify();
        };
        auto& group = realm->read_group();
        TableRef ta = group.get_table("class_A");
        TableRef tb = group.get_table("class_B");
        ColKey cv = ta->get_column_key("v"), cs = ta->get_column_key("s"), ci = ta->get_column_key("ints");
        ColKey cx = tb->get_column_key("x");
        realm->begin_transaction();
        std::vector<Obj> objs;
        for (int i = 0; i < 6; ++i)
            objs.push_back(ta->create_object_with_primary_key(i).set(cv, (i * 7) % 10).set(cs, "s"));
        {
            auto l = objs[0].get_list<int64_t>(ci);
            for (int64_t x : {5, 3, 9, 3, 1, 7})
                l.add(x);
        }
        tb->create_object().set(cx, 1);
        // A list of Mixed holding a nested list: changes inside the nested
        // list reach the notifier as paths, not indices.
        TableRef tc = group.get_table("class_C");
        ColKey cm = tc->get_column_key("m");
        Obj cobj = tc->create_object();
        {
            auto l = cobj.get_list<Mixed>(cm);
            l.add(Mixed(1));
            l.insert_collection(1, CollectionType::List);
            l.get_list(1)->add(Mixed(5));
            l.add(Mixed(3));
        }
        realm->commit_transaction();

        std::string log;
        auto cb = [&](const char* name) {
            return [&log, name](CollectionChangeSet c) {
                log += std::string("      ") + name + ": " + rn_changes(c) + "\n";
            };
        };

        Results all(realm, ta);
        Results big = Results(realm, ta->where().greater(cv, 3)).sort({{"v", false}});
        Results distinct_v = Results(realm, ta).distinct({{"v"}});
        Results bview(realm, tb);
        List lst(realm, objs[0], ci);
        Results lr_plain = lst.as_results();
        Results lr_sorted = lst.sort({{"self", true}});
        Results lr_desc = lst.sort({{"self", false}});
        Results lr_distinct = lst.as_results().distinct({{"self"}});

        util::LogCategory::notification.set_default_level_threshold(util::Logger::Level::debug);
        rec->set_level_threshold(util::Logger::Level::debug);
        NotificationToken t_all = all.add_notification_callback(cb("all"));
        NotificationToken t_big = big.add_notification_callback(cb("v>3 desc"));
        NotificationToken t_dis = distinct_v.add_notification_callback(cb("distinct v"));
        NotificationToken t_lp = lr_plain.add_notification_callback(cb("list"));
        NotificationToken t_ls = lr_sorted.add_notification_callback(cb("list asc"));
        NotificationToken t_ld = lr_desc.add_notification_callback(cb("list desc"));
        NotificationToken t_ldi = lr_distinct.add_notification_callback(cb("list distinct"));
        std::printf("    created:\n%s", rec->created.c_str());
        log.clear();
        advance();
        std::printf("    logged run:\n%s    run logs %d\n", log.c_str(), rec->ran);
        util::LogCategory::notification.set_default_level_threshold(old_level);
        rec->set_level_threshold(old_level);

        // A sorted list Results whose callback is dropped while nothing has
        // read it: once dropped, the notifier must stop running.
        Results lr_unused = lst.sort({{"self", false}});
        NotificationToken t_lu = lr_unused.add_notification_callback(cb("list unused"));
        List mixed_list(realm, cobj, cm);
        Results lr_mixed = mixed_list.as_results();
        NotificationToken t_lm = lr_mixed.add_notification_callback(cb("mixed list"));
        log.clear();
        advance();
        std::printf("    late tokens:\n%s", log.c_str());

        auto show = [&] {
            std::string s = "      all " + std::to_string(all.size()) + " big [";
            for (size_t i = 0; i < big.size(); ++i)
                s += std::to_string(big.get(i).get<int64_t>(cv)) + " ";
            s += "] distinct " + std::to_string(distinct_v.size()) + " list [";
            for (size_t i = 0; i < lr_sorted.size(); ++i)
                s += std::to_string(lr_sorted.get<int64_t>(i)) + " ";
            s += "] desc [";
            for (size_t i = 0; i < lr_desc.size(); ++i)
                s += std::to_string(lr_desc.get<int64_t>(i)) + " ";
            s += "] distinct [";
            for (size_t i = 0; i < lr_distinct.size(); ++i)
                s += std::to_string(lr_distinct.get<int64_t>(i)) + " ";
            std::printf("%s]\n", s.c_str());
        };
        auto step = [&](const char* what, std::function<void()> f) {
            log.clear();
            if (f) {
                realm->begin_transaction();
                f();
                realm->commit_transaction();
            }
            alloc_begin();
            advance();
            alloc_end(what);
            std::printf("    %s:\n%s", what, log.c_str());
            alloc_begin();
            try {
                show();
            }
            catch (const std::exception& e) {
                std::printf("      evaluate threw: %s\n", e.what());
            }
            alloc_end("evaluate");
        };
        auto lst_of = [&] {
            return objs[0].get_list<int64_t>(ci);
        };
        step("initial", nullptr);
        step("modify v of obj 1", [&] { objs[1].set(cv, 8); });
        step("modify s only", [&] { objs[2].set(cs, "t"); });
        step("insert objects", [&] {
            objs.push_back(ta->create_object_with_primary_key(10).set(cv, 9));
            objs.push_back(ta->create_object_with_primary_key(11).set(cv, 0));
        });
        step("delete obj 3", [&] { objs[3].remove(); });
        step("other table", [&] { tb->create_object().set(cx, 2); });
        step("list add", [&] { lst_of().add(4); });
        step("list set", [&] { lst_of().set(0, 0); });
        step("list erase", [&] { lst_of().remove(2); });
        step("list move", [&] { lst_of().move(0, 3); });
        step("list clear+add", [&] {
            auto l = lst_of();
            l.clear();
            l.add(2);
            l.add(2);
            l.add(1);
        });
        step("no-op", nullptr);
        step("nested list add", [&] { cobj.get_list<Mixed>(cm).get_list(1)->add(Mixed(6)); });
        step("nested list set", [&] { cobj.get_list<Mixed>(cm).get_list(1)->set(0, Mixed(7)); });
        std::printf("      mixed list size %zu\n", lr_mixed.size());
        alloc_begin();
        t_big = {};
        t_ls = {};
        t_lu = {};
        t_lm = {};
        alloc_end("four tokens dropped");
        step("after drop", [&] { objs[4].set(cv, 6); });
        step("list add after drop", [&] { lst_of().add(8); });
        step("delete list owner", [&] { objs[0].remove(); });
        step("after owner deleted", [&] { objs[1].set(cv, 1); });
        std::printf("    run logs %d\n", rec->ran);
        alloc_begin();
        t_all = {};
        t_dis = {};
        t_lp = {};
        t_ld = {};
        t_ldi = {};
        alloc_end("tokens dropped");
        advance();
        NotificationToken t_b = bview.add_notification_callback(cb("b"));
        log.clear();
        advance();
        std::printf("    b first:\n%s      b size %zu\n", log.c_str(), bview.size());
        realm->close();
        holder->close();
    }
    util::Logger::set_default_logger(orig_logger);
    util::LogCategory::notification.set_default_level_threshold(old_level);
    Realm::delete_files(cfg.path);
    rmdir(dir.c_str());
}

// Records the notification category's messages, without the DB logger's
// "DB: <hash> Thread <id>: " prefix and with timings replaced by "N".
struct CnRecorder : realm::util::Logger {
    std::string out;
    void do_log(const realm::util::LogCategory& cat, Level, const std::string& msg) override
    {
        if (cat.get_name() != realm::util::LogCategory::notification.get_name())
            return;
        std::string m = msg;
        if (m.rfind("DB: ", 0) == 0) {
            auto p = m.find(": ", 4);
            if (p != std::string::npos)
                m = m.substr(p + 2);
        }
        std::string r;
        for (size_t i = 0; i < m.size(); ++i) {
            if (std::isdigit((unsigned char)m[i])) {
                size_t j = i;
                while (j < m.size() && std::isdigit((unsigned char)m[j]))
                    ++j;
                if (m.compare(j, 3, " us") == 0) {
                    r += "N";
                    i = j - 1;
                    continue;
                }
            }
            r += m[i];
        }
        out += "      [" + r + "]\n";
    }
};

static void collection_notifier_checks()
{
    using namespace realm;
    std::printf("collection_notifier:\n");
    char tmpl[] = "/tmp/rcnXXXXXX";
    std::string dir = mkdtemp(tmpl);
    auto old_notif = util::LogCategory::notification.get_default_level_threshold();
    auto old_storage = util::LogCategory::storage.get_default_level_threshold();
    auto orig_logger = util::Logger::get_default_logger();
    auto rec = std::make_shared<CnRecorder>();
    util::Logger::set_default_logger(rec);

    RealmConfig cfg;
    cfg.path = dir + "/cn.realm";
    cfg.schema = Schema{
        {"A",
         {{"id", PropertyType::Int, Property::IsPrimary{true}},
          {"v", PropertyType::Int},
          {"w", PropertyType::Int},
          {"link", PropertyType::Object | PropertyType::Nullable, "B"},
          {"ints", PropertyType::Int | PropertyType::Array}}},
        {"B", {{"x", PropertyType::Int}, {"y", PropertyType::Int}}},
        {"P", {{"n", PropertyType::Int}}},
    };
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    {
        auto realm = Realm::get_shared_realm(cfg);
        RealmConfig cfg2 = cfg;
        cfg2.scheduler = util::Scheduler::make_dummy();
        auto holder = Realm::get_shared_realm(cfg2);
        auto coord = _impl::RealmCoordinator::get_coordinator(cfg.path);
        auto& group = realm->read_group();
        TableRef ta = group.get_table("class_A");
        TableRef tb = group.get_table("class_B");
        TableRef tp = group.get_table("class_P");
        ColKey cv = ta->get_column_key("v"), cw = ta->get_column_key("w"), cl = ta->get_column_key("link"),
               ci = ta->get_column_key("ints");
        ColKey cx = tb->get_column_key("x"), cy = tb->get_column_key("y"), cn = tp->get_column_key("n");
        realm->begin_transaction();
        std::vector<Obj> as, bs;
        for (int i = 0; i < 4; ++i)
            bs.push_back(tb->create_object().set(cx, i).set(cy, 10 * i));
        for (int i = 0; i < 8; ++i)
            as.push_back(ta->create_object_with_primary_key(i).set(cv, i).set(cw, 0).set(cl, bs[i % 4].get_key()));
        for (int i = 0; i < 3; ++i)
            tp->create_object().set(cn, i);
        {
            auto l = as[0].get_list<int64_t>(ci);
            for (int64_t x : {1, 2, 3, 4})
                l.add(x);
        }
        realm->commit_transaction();

        std::string log;
        auto cb = [&](const char* name) {
            return [&log, name](CollectionChangeSet c) {
                std::vector<int64_t> keys;
                for (auto& kv : c.columns)
                    keys.push_back(kv.first);
                std::sort(keys.begin(), keys.end());
                std::string cols;
                for (auto k : keys)
                    cols += " " + std::to_string(k) + rn_indexes(c.columns.at(k));
                log += std::string("      ") + name + ": " + rn_changes(c) + " cols " +
                       std::to_string(c.columns.size()) + cols + "\n";
            };
        };
        auto advance = [&] {
            coord->on_change();
            realm->notify();
        };
        auto kpa = [&](const char* table, std::vector<std::string> paths) {
            return realm->create_key_path_array(table, paths);
        };

        // Callbacks with and without key-path filters on one notifier, on a
        // notifier whose every callback is filtered, and on one without links.
        Results all_a(realm, ta);
        Results filtered_a(realm, ta);
        Results all_p(realm, tp);
        Results sorted_p = Results(realm, tp).sort({{"n", false}});
        List lst(realm, as[0], ci);
        Object obj(realm, as[1]);
        Object obj_f(realm, as[2]);

        util::LogCategory::storage.set_default_level_threshold(util::Logger::Level::trace);
        util::LogCategory::notification.set_default_level_threshold(util::Logger::Level::trace);
        rec->set_level_threshold(util::Logger::Level::trace);
        NotificationToken t_plain = all_a.add_notification_callback(cb("a plain"));
        NotificationToken t_v = all_a.add_notification_callback(cb("a {v}"), kpa("A", {"v"}));
        NotificationToken t_lx = all_a.add_notification_callback(cb("a {link.x}"), kpa("A", {"link.x"}));
        NotificationToken t_f1 = filtered_a.add_notification_callback(cb("f {w}"), kpa("A", {"w"}));
        NotificationToken t_f2 = filtered_a.add_notification_callback(cb("f {link.y}"), kpa("A", {"link.y", "v"}));
        NotificationToken t_p = all_p.add_notification_callback(cb("p"));
        NotificationToken t_sp = sorted_p.add_notification_callback(cb("p desc"));
        NotificationToken t_l = lst.add_notification_callback(cb("list"));
        NotificationToken t_o = obj.add_notification_callback(cb("obj"));
        NotificationToken t_of = obj_f.add_notification_callback(cb("obj {link.x}"), kpa("A", {"link.x"}));
        rec->out.clear();
        advance();
        std::printf("    first run:\n%s    logs:\n%s", log.c_str(), rec->out.c_str());

        auto step = [&](const char* what, std::function<void()> f, bool logs) {
            log.clear();
            if (f) {
                realm->begin_transaction();
                f();
                realm->commit_transaction();
            }
            rec->out.clear();
            if (logs) {
                advance();
            }
            else {
                util::LogCategory::storage.set_default_level_threshold(old_storage);
                util::LogCategory::notification.set_default_level_threshold(old_notif);
                rec->set_level_threshold(old_storage);
                alloc_begin();
                advance();
                alloc_end(what);
                util::LogCategory::storage.set_default_level_threshold(util::Logger::Level::trace);
                util::LogCategory::notification.set_default_level_threshold(util::Logger::Level::trace);
                rec->set_level_threshold(util::Logger::Level::trace);
            }
            std::printf("    %s:\n%s", what, log.c_str());
            if (logs)
                std::printf("    logs:\n%s", rec->out.c_str());
        };
        step("no-op", nullptr, true);
        step("modify v", [&] { as[1].set(cv, 100); }, true);
        step("modify w", [&] { as[2].set(cw, 5); }, false);
        step("modify b.x", [&] { bs[1].set(cx, 50); }, true);
        step("modify b.y", [&] { bs[2].set(cy, 60); }, false);
        step("p ranges", [&] {
            for (int i = 0; i < 5; ++i)
                tp->create_object().set(cn, 10 + i);
            tp->get_object(1).set(cn, 7);
        }, true);
        step("p deletes", [&] {
            auto k0 = tp->get_object(0).get_key(), k2 = tp->get_object(2).get_key();
            tp->remove_object(k0);
            tp->remove_object(k2);
        }, true);
        step("list clear", [&] { as[0].get_list<int64_t>(ci).clear(); }, true);
        step("list add", [&] { as[0].get_list<int64_t>(ci).add(9); }, false);

        // suppress_next: outside a write it throws; inside, the writer's
        // own change is skipped for that callback only.
        try {
            t_p.suppress_next();
            std::printf("    suppress outside write: no throw\n");
        }
        catch (const std::exception& e) {
            std::printf("    suppress outside write: %s\n", e.what());
        }
        step("suppressed p", [&] {
            tp->create_object().set(cn, 99);
            t_p.suppress_next();
        }, true);
        step("unsuppressed p", [&] { tp->create_object().set(cn, 98); }, false);

        // Callbacks that drop tokens and add callbacks while being delivered.
        std::vector<NotificationToken> extra;
        NotificationToken t_drop;
        t_drop = all_p.add_notification_callback([&](CollectionChangeSet c) {
            log += "      dropper: " + rn_changes(c) + "\n";
            t_sp = {};
            t_drop = {};
            extra.push_back(all_p.add_notification_callback(cb("p late")));
        });
        step("dropper initial", nullptr, false);
        step("dropper runs", [&] { tp->create_object().set(cn, 97); }, false);
        step("after dropper", [&] { tp->create_object().set(cn, 96); }, false);

        // A callback that drops itself while being delivered: the next
        // callback on the same notifier must still be called.
        NotificationToken t_self, t_next;
        t_self = all_p.add_notification_callback([&](CollectionChangeSet c) {
            log += "      self-dropper: " + rn_changes(c) + "\n";
            t_self = {};
        });
        t_next = all_p.add_notification_callback(cb("p next"));
        step("self-dropper initial", nullptr, false);
        step("after self-dropper", [&] { tp->create_object().set(cn, 95); }, false);

        // The callback at index 0 of a notifier drops itself while being
        // delivered: the one after it moves to index 0 and is still called.
        Results first_p(realm, tp);
        NotificationToken t_first, t_second;
        t_first = first_p.add_notification_callback([&](CollectionChangeSet c) {
            log += "      first self-dropper: " + rn_changes(c) + "\n";
            t_first = {};
        });
        t_second = first_p.add_notification_callback(cb("p second"));
        step("index 0 self-dropper initial", nullptr, false);
        step("after index 0 self-dropper", [&] { tp->create_object().set(cn, 92); }, false);
        t_second = {};

        // The first filtered callback on a notifier whose callbacks had no
        // filters: the related tables are recomputed on the next run.
        extra.push_back(all_p.add_notification_callback(cb("p {n}"), kpa("P", {"n"})));
        step("first filter added", [&] { tp->create_object().set(cn, 94); }, false);
        extra.push_back(all_p.add_notification_callback(cb("p plain 2")));
        step("plain added after filter", [&] { tp->create_object().set(cn, 93); }, false);

        // Remove a filtered callback: the notifier recomputes its filters.
        alloc_begin();
        t_lx = {};
        t_f2 = {};
        alloc_end("filtered tokens dropped");
        step("b.x after drop", [&] { bs[1].set(cx, 51); }, false);
        step("v after drop", [&] { as[3].set(cv, 33); }, true);
        step("delete list owner", [&] { as[0].remove(); }, true);
        step("delete obj", [&] { as[1].remove(); }, true);

        alloc_begin();
        t_plain = {};
        t_v = {};
        t_f1 = {};
        t_p = {};
        t_l = {};
        t_o = {};
        t_of = {};
        t_next = {};
        extra.clear();
        alloc_end("tokens dropped");
        util::LogCategory::storage.set_default_level_threshold(old_storage);
        util::LogCategory::notification.set_default_level_threshold(old_notif);
        rec->set_level_threshold(old_storage);
        advance();
        realm->close();
        holder->close();
    }
    util::Logger::set_default_logger(orig_logger);
    util::LogCategory::storage.set_default_level_threshold(old_storage);
    util::LogCategory::notification.set_default_level_threshold(old_notif);
    Realm::delete_files(cfg.path);
    rmdir(dir.c_str());
}


#include <realm/object-store/sectioned_results.hpp>

static std::string sr_changes(const realm::SectionedResultsChangeSet& c)
{
    auto vec = [](const std::vector<realm::IndexSet>& v) {
        std::string s = "[";
        for (auto& x : v)
            s += rn_indexes(x);
        return s + "]";
    };
    return "ins " + vec(c.insertions) + " mod " + vec(c.modifications) + " del " + vec(c.deletions) + " +sec " +
           rn_indexes(c.sections_to_insert) + " -sec " + rn_indexes(c.sections_to_delete);
}

static std::string sr_mixed(realm::Mixed m)
{
    std::ostringstream os;
    os << m;
    return os.str();
}

static void sectioned_results_checks()
{
    using namespace realm;
    std::printf("sectioned_results:\n");
    char tmpl[] = "/tmp/rsrXXXXXX";
    std::string dir = mkdtemp(tmpl);
    RealmConfig cfg;
    cfg.path = dir + "/sr.realm";
    cfg.schema = Schema{
        {"N",
         {{"name", PropertyType::String},
          {"n", PropertyType::Int},
          {"bin", PropertyType::Data},
          {"link", PropertyType::Object | PropertyType::Nullable, "N"},
          {"strs", PropertyType::String | PropertyType::Array}}},
    };
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    {
        auto realm = Realm::get_shared_realm(cfg);
        RealmConfig cfg2 = cfg;
        cfg2.scheduler = util::Scheduler::make_dummy();
        auto holder = Realm::get_shared_realm(cfg2);
        auto coord = _impl::RealmCoordinator::get_coordinator(cfg.path);
        auto& group = realm->read_group();
        TableRef t = group.get_table("class_N");
        ColKey cname = t->get_column_key("name"), cn = t->get_column_key("n"), cbin = t->get_column_key("bin"),
               clink = t->get_column_key("link"), cstrs = t->get_column_key("strs");
        const char* names[] = {"apple", "Avocado", "banana", "blueberry-and-a-long-tail", "", "cherry",
                               "apricot", "c", "", "beetroot-is-also-quite-long"};
        realm->begin_transaction();
        std::vector<Obj> objs;
        for (int i = 0; i < 10; ++i) {
            std::string b(i % 4 == 0 ? 0 : 20 + i, char('a' + i));
            objs.push_back(t->create_object().set(cname, names[i]).set(cn, i).set(cbin, BinaryData(b.data(), b.size())));
        }
        objs[0].set(clink, objs[1].get_key());
        {
            auto l = objs[0].get_list<String>(cstrs);
            for (const char* s : {"kiwi", "", "kale", "lime", "a-very-long-string-key-value", "k"})
                l.add(s);
        }
        realm->commit_transaction();
        auto advance = [&] {
            coord->on_change();
            realm->notify();
        };
        auto show = [&](const char* what, SectionedResults& sr) {
            std::printf("    %s: %zu sections\n", what, sr.size());
            for (size_t i = 0; i < sr.size(); ++i) {
                auto sec = sr[i];
                std::printf("      [%zu] key %s index %zu size %zu:", i, sr_mixed(sec.key()).c_str(), sec.index(),
                            sec.size());
                for (size_t j = 0; j < sec.size(); ++j)
                    std::printf(" %s", sr_mixed(sec[j]).c_str());
                std::printf("\n");
            }
        };
        auto expect = [&](const char* what, auto f) {
            alloc_begin();
            try {
                f();
                alloc_end(what);
                std::printf("    %s: no throw\n", what);
            }
            catch (const std::exception& e) {
                alloc_end(what);
                std::printf("    %s: %s\n", what, e.what());
            }
        };

        // Built-in first letter over objects and over a list of strings.
        Results all(realm, t);
        alloc_begin();
        auto by_letter = all.sectioned_results(Results::SectionedResultsOperator::FirstLetter, StringData("name"));
        alloc_end("first letter ctor");
        alloc_begin();
        size_t n0 = by_letter.size();
        alloc_end("first letter evaluate");
        std::printf("    first letter size %zu valid %d frozen %d\n", n0, by_letter.is_valid(), by_letter.is_frozen());
        show("first letter", by_letter);
        List strs(realm, objs[0], cstrs);
        auto str_results = strs.as_results();
        auto by_letter_str = str_results.sectioned_results(Results::SectionedResultsOperator::FirstLetter);
        alloc_begin();
        by_letter_str.size();
        alloc_end("string list evaluate");
        show("string list", by_letter_str);
        expect("unknown operator",
               [&] { all.sectioned_results(Results::SectionedResultsOperator(1), StringData("name")); });

        // A user key function: n % 3, strings, binaries, nulls.
        auto by_mod = all.sectioned_results([cn](Mixed v, const std::shared_ptr<Realm>& r) -> Mixed {
            auto o = r->read_group().get_object(v.get_link());
            return Mixed(o.get<int64_t>(cn) % 3);
        });
        show("n % 3", by_mod);
        auto by_name = all.sectioned_results([cname](Mixed v, const std::shared_ptr<Realm>& r) -> Mixed {
            auto o = r->read_group().get_object(v.get_link());
            return Mixed(o.get<StringData>(cname));
        });
        alloc_begin();
        by_name.size();
        alloc_end("by name evaluate");
        show("by name", by_name);
        auto by_bin = all.sectioned_results([cbin](Mixed v, const std::shared_ptr<Realm>& r) -> Mixed {
            auto o = r->read_group().get_object(v.get_link());
            return Mixed(o.get<BinaryData>(cbin));
        });
        alloc_begin();
        by_bin.size();
        alloc_end("by binary evaluate");
        std::printf("    by binary: %zu sections\n", by_bin.size());
        for (size_t i = 0; i < by_bin.size(); ++i)
            std::printf("      [%zu] size %zu len %zu\n", i, by_bin[i].size(), by_bin[i].key().get_binary().size());
        auto by_null = all.sectioned_results([cn](Mixed v, const std::shared_ptr<Realm>& r) -> Mixed {
            auto o = r->read_group().get_object(v.get_link());
            return o.get<int64_t>(cn) < 5 ? Mixed() : Mixed(o.get<int64_t>(cn) > 7);
        });
        show("null or bool", by_null);
        auto by_link = all.sectioned_results([](Mixed v, const std::shared_ptr<Realm>&) -> Mixed { return v; });
        expect("link keys", [&] { by_link.size(); });

        // Lookups and their errors.
        expect("section 99", [&] { by_letter[99]; });
        expect("key b", [&] {
            auto s = by_letter[Mixed("b")];
            std::printf("      key b index %zu size %zu\n", s.index(), s.size());
        });
        expect("key zz", [&] { by_letter[Mixed("zz")]; });
        expect("key 42", [&] { by_mod[Mixed(42)]; });
        expect("row 99", [&] { by_letter[0][99]; });

        // Snapshot and freeze copy the sections and buffer their keys.
        alloc_begin();
        auto snap = by_name.snapshot();
        alloc_end("snapshot");
        show("snapshot", snap);
        std::printf("    snapshot frozen %d\n", snap.is_frozen());
        auto frozen_realm = realm->freeze();
        alloc_begin();
        auto frozen = by_letter.freeze(frozen_realm);
        alloc_end("freeze");
        show("frozen", frozen);
        std::printf("    frozen frozen %d\n", frozen.is_frozen());

        // Notifications: whole results, one section, a section that appears,
        // and a callback with key paths copied through the section.
        std::string log;
        auto cb = [&](const char* name) {
            return [&log, name](SectionedResultsChangeSet c) {
                log += std::string("      ") + name + ": " + sr_changes(c) + "\n";
            };
        };
        NotificationToken t_all = by_letter.add_notification_callback(cb("all"));
        auto sec_b = by_letter[Mixed("b")];
        NotificationToken t_b = sec_b.add_notification_callback(cb("b"));
        NotificationToken t_mod = by_mod.add_notification_callback(cb("mod"));
        // The section's key buffer is the filter's storage: keep it alive.
        auto sec_c = by_letter[Mixed("c")];
        NotificationToken t_z =
            sec_c.add_notification_callback(cb("c {n}"), realm->create_key_path_array("N", {"n"}));
        NotificationToken t_mk = by_mod.add_notification_callback(cb("mod {name}"),
                                                                  realm->create_key_path_array("N", {"name"}));
        auto step = [&](const char* what, std::function<void()> f) {
            log.clear();
            if (f) {
                realm->begin_transaction();
                f();
                realm->commit_transaction();
            }
            alloc_begin();
            advance();
            alloc_end(what);
            std::printf("    %s:\n%s", what, log.c_str());
        };
        step("initial", nullptr);
        step("rename within b", [&] { objs[2].set(cname, "berry"); });
        step("move b to z", [&] { objs[3].set(cname, "zucchini"); });
        step("modify n", [&] { objs[5].set(cn, 13); });
        step("new section x", [&] { t->create_object().set(cname, "xigua").set(cn, 4); });
        step("remove b rows", [&] {
            objs[2].remove();
            objs[9].remove();
        });
        step("all c gone", [&] {
            objs[5].remove();
            objs[7].remove();
        });
        step("bulk insert", [&] {
            for (int i = 0; i < 6; ++i)
                t->create_object().set(cname, i % 2 ? "bob" : "cid").set(cn, 20 + i);
        });
        show("after changes", by_letter);

        // A section accessor whose key left the results.
        auto sec_z = by_letter[Mixed("z")];
        realm->begin_transaction();
        objs[3].remove();
        realm->commit_transaction();
        advance();
        std::printf("    section z valid %d\n", sec_z.is_valid());
        expect("stale key", [&] { sec_z.key(); });
        expect("stale size", [&] { sec_z.size(); });

        // A new key function starts over.
        alloc_begin();
        by_mod.reset_section_callback([cn](Mixed v, const std::shared_ptr<Realm>& r) -> Mixed {
            auto o = r->read_group().get_object(v.get_link());
            return Mixed(o.get<int64_t>(cn) % 2 == 0);
        });
        alloc_end("reset callback");
        show("n even", by_mod);
        step("after reset", [&] { objs[4].set(cn, 5); });

        // Filtered callbacks on sections that disappear, come back, and
        // move to a lower index while one of their rows is modified.
        realm->begin_transaction();
        Obj quince = t->create_object().set(cname, "quince").set(cn, 30);
        Obj mango = t->create_object().set(cname, "mango").set(cn, 31);
        t->create_object().set(cname, "melon").set(cn, 32);
        realm->commit_transaction();
        advance();
        expect("section at size", [&] { by_letter[by_letter.size()]; });
        auto sec_q = by_letter[Mixed("q")];
        auto sec_m = by_letter[Mixed("m")];
        NotificationToken t_q = sec_q.add_notification_callback(cb("q"));
        NotificationToken t_m = sec_m.add_notification_callback(cb("m"));
        step("q and m initial", nullptr);
        step("q gone", [&] { quince.remove(); });
        step("q back", [&] { t->create_object().set(cname, "quail").set(cn, 33); });
        step("A gone, m modified", [&] {
            objs[1].remove();
            mango.set(cn, 34);
        });
        show("q and m", by_letter);
        t_q = {};
        t_m = {};

        // The same on a fresh SectionedResults that only has filtered
        // callbacks, with nothing reading it between notifications.
        {
            Results all2(realm, t);
            auto fl = all2.sectioned_results(Results::SectionedResultsOperator::FirstLetter, StringData("name"));
            realm->begin_transaction();
            Obj pear = t->create_object().set(cname, "pear").set(cn, 40);
            Obj kumquat = t->create_object().set(cname, "kumquat").set(cn, 41);
            realm->commit_transaction();
            show("fresh", fl);
            auto sec_p = fl[Mixed("p")];
            auto sec_k = fl[Mixed("k")];
            NotificationToken t_p = sec_p.add_notification_callback(cb("p"));
            NotificationToken t_k = sec_k.add_notification_callback(cb("k"));
            step("p and k initial", nullptr);
            step("p gone", [&] { pear.remove(); });
            step("p back", [&] { t->create_object().set(cname, "plum").set(cn, 42); });
            step("a gone, k modified", [&] {
                objs[0].remove();
                objs[6].remove();
                kumquat.set(cn, 43);
            });
            show("fresh after", fl);
        }

        alloc_begin();
        t_all = {};
        t_b = {};
        t_mod = {};
        t_z = {};
        t_mk = {};
        alloc_end("tokens dropped");
        alloc_begin();
        {
            auto tmp = std::move(snap);
        }
        alloc_end("snapshot destroyed");
        frozen_realm->close();
        realm->close();
        holder->close();
    }
    Realm::delete_files(cfg.path);
    rmdir(dir.c_str());
}
#include <realm/object-store/impl/deep_change_checker.hpp>
// DeepChangeChecker, the key-path checkers and find_related_tables, driven
// directly with a hand-built TransactionChangeInfo.
static void deep_change_checker_checks()
{
    using namespace realm;
    using _impl::DeepChangeChecker;
    std::printf("deep_change_checker:\n");
    char tmpl[] = "/tmp/rdccXXXXXX";
    std::string dir = mkdtemp(tmpl);
    RealmConfig cfg;
    cfg.path = dir + "/dcc.realm";
    cfg.schema = Schema{
        {"N",
         {{"v", PropertyType::Int},
          {"w", PropertyType::Int},
          {"next", PropertyType::Object | PropertyType::Nullable, "N"},
          {"leaf", PropertyType::Object | PropertyType::Nullable, "L"},
          {"lst", PropertyType::Object | PropertyType::Array, "L"},
          {"st", PropertyType::Object | PropertyType::Set, "L"},
          {"dict", PropertyType::Object | PropertyType::Dictionary | PropertyType::Nullable, "L"},
          {"any", PropertyType::Mixed | PropertyType::Nullable},
          {"anys", PropertyType::Mixed | PropertyType::Array | PropertyType::Nullable},
          {"anyset", PropertyType::Mixed | PropertyType::Set | PropertyType::Nullable},
          {"anydict", PropertyType::Mixed | PropertyType::Dictionary | PropertyType::Nullable}},
         {{"parents", PropertyType::LinkingObjects | PropertyType::Array, "N", "next"}}},
        {"L",
         {{"x", PropertyType::Int},
          {"y", PropertyType::Int}},
         {{"back", PropertyType::LinkingObjects | PropertyType::Array, "N", "leaf"}}},
        {"Z", {{"z", PropertyType::Int}}},
    };
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    {
        auto realm = Realm::get_shared_realm(cfg);
        RealmConfig cfg2 = cfg;
        cfg2.scheduler = util::Scheduler::make_dummy();
        auto holder = Realm::get_shared_realm(cfg2);
        auto& group = realm->read_group();
        TableRef tn = group.get_table("class_N");
        TableRef tl = group.get_table("class_L");
        TableRef tz = group.get_table("class_Z");
        ColKey cv = tn->get_column_key("v"), cw = tn->get_column_key("w"), cnext = tn->get_column_key("next"),
               cleaf = tn->get_column_key("leaf"), clst = tn->get_column_key("lst"), cst = tn->get_column_key("st"),
               cdict = tn->get_column_key("dict"), cany = tn->get_column_key("any"),
               canys = tn->get_column_key("anys"), canyset = tn->get_column_key("anyset"),
               canydict = tn->get_column_key("anydict");
        ColKey cx = tl->get_column_key("x"), cy = tl->get_column_key("y"), cz = tz->get_column_key("z");
        realm->begin_transaction();
        std::vector<Obj> n, l;
        for (int i = 0; i < 12; ++i)
            l.push_back(tl->create_object().set(cx, i).set(cy, 100 + i));
        for (int i = 0; i < 16; ++i)
            n.push_back(tn->create_object().set(cv, i).set(cw, 0));
        tz->create_object().set(cz, 1);
        // a chain n0 -> n1 -> n2 -> n3 -> n4 -> n5 (leaf l5), a cycle n6 <-> n7
        for (int i = 0; i < 5; ++i)
            n[i].set(cnext, n[i + 1].get_key());
        n[5].set(cleaf, l[5].get_key());
        n[6].set(cnext, n[7].get_key());
        n[7].set(cnext, n[6].get_key());
        n[7].set(cleaf, l[7].get_key());
        n[8].get_linklist(clst).add(l[1].get_key());
        n[8].get_linklist(clst).add(l[8].get_key());
        n[9].get_linkset(cst).insert(l[2].get_key());
        n[9].get_linkset(cst).insert(l[9].get_key());
        n[10].get_dictionary(cdict).insert("a", l[3].get_key());
        n[10].get_dictionary(cdict).insert("b", l[10].get_key());
        n[11].set(cany, Mixed(ObjLink(tl->get_key(), l[4].get_key())));
        n[12].get_list<Mixed>(canys).add(Mixed(5));
        n[12].get_list<Mixed>(canys).add(Mixed(ObjLink(tl->get_key(), l[6].get_key())));
        n[12].get_list<Mixed>(canys).add(Mixed(ObjLink(tn->get_key(), n[2].get_key())));
        n[13].get_set<Mixed>(canyset).insert(Mixed("s"));
        n[13].get_set<Mixed>(canyset).insert(Mixed(ObjLink(tl->get_key(), l[11].get_key())));
        n[14].get_dictionary(canydict).insert("k", Mixed(ObjLink(tl->get_key(), l[0].get_key())));
        n[14].get_dictionary(canydict).insert("m", Mixed(ObjLink(tn->get_key(), n[1].get_key())));
        n[14].get_dictionary(canydict).insert("z", Mixed(7));
        n[15].set(cnext, n[15].get_key());
        n[15].set(cleaf, l[0].get_key());
        realm->commit_transaction();

        auto col_name = [&](ColKey c) -> std::string {
            if (!c)
                return "null";
            for (auto t : {tn, tl, tz}) {
                if (t->valid_column(c) && t->get_column_key(t->get_column_name(c)) == c)
                    return std::string(t->get_name()) + "." + std::string(t->get_column_name(c));
            }
            return "?" + std::to_string(c.value);
        };
        auto tname = [&](TableKey k) {
            return std::string(group.get_table(k)->get_name());
        };
        auto show_related = [&](const char* what, ConstTableRef t, const KeyPathArray& kpa) {
            DeepChangeChecker::RelatedTables related;
            alloc_begin();
            DeepChangeChecker::find_related_tables(related, *t, kpa);
            alloc_end(what);
            std::printf("    related %s:", what);
            for (auto& r : related) {
                std::printf(" %s[", tname(r.table_key).c_str());
                for (auto c : r.links)
                    std::printf(" %s", col_name(c).c_str());
                std::printf(" ]");
            }
            std::printf("\n");
            return related;
        };
        auto kpa_of = [&](const char* cls, std::vector<std::string> paths) {
            return realm->create_key_path_array(cls, paths);
        };
        KeyPathArray none;
        KeyPathArray empty_paths{{}, {}};
        auto rel_n = show_related("N", tn, none);
        show_related("L", tl, none);
        show_related("Z", tz, none);
        show_related("N empty paths", tn, empty_paths);
        KeyPathArray kp_back = kpa_of("L", {"back.v", "x"});
        auto rel_l_back = show_related("L back.v", tl, kp_back);
        KeyPathArray kp_parents = kpa_of("N", {"parents.parents.v"});
        auto rel_n_parents = show_related("N parents.parents.v", tn, kp_parents);
        // N's backlink column for N.next, named under the wrong table: the
        // pair must match on both the table and the column.
        ColKey cparents = tn->get_opposite_column(cnext);
        KeyPathArray kp_wrong_table{{{tl->get_key(), cparents}}, {{tz->get_key(), cparents}}};
        show_related("N backlink under L and Z", tn, kp_wrong_table);
        KeyPathArray kp_right_table{{{tn->get_key(), cparents}}};
        show_related("N backlink under N", tn, kp_right_table);
        KeyPathArray kp_mixed{{{tn->get_key(), canys}, {tl->get_key(), cx}}};
        show_related("N anys.x", tn, kp_mixed);

        auto keys_str = [&](const std::vector<ColKey>& v) {
            std::string s;
            for (auto c : v)
                s += " " + col_name(c);
            return s;
        };
        // Every object of N against `info`, in order, then again in reverse
        // (the not-modified cache and the depth-exceeded marks carry over).
        auto run = [&](const char* what, _impl::TransactionChangeInfo& info, const KeyPathArray& kpa,
                       const DeepChangeChecker::RelatedTables& rel, bool all_filtered, ConstTableRef root,
                       std::vector<ObjKey> keys) {
            std::string r1, r2, r3;
            alloc_begin();
            {
                DeepChangeChecker dcc(info, *root, rel, kpa, all_filtered);
                for (auto k : keys)
                    r1 += dcc(k) ? '1' : '0';
                for (auto it = keys.rbegin(); it != keys.rend(); ++it)
                    r1 += dcc(*it) ? '1' : '0';
            }
            alloc_end((std::string(what) + " deep").c_str());
            alloc_begin();
            {
                _impl::CollectionKeyPathChangeChecker c(info, *root, rel, kpa, all_filtered);
                for (auto k : keys)
                    r2 += c(k) ? '1' : '0';
            }
            alloc_end((std::string(what) + " collection kp").c_str());
            alloc_begin();
            {
                _impl::ObjectKeyPathChangeChecker c(info, *root, rel, kpa, all_filtered);
                for (auto k : keys) {
                    try {
                        auto v = c(k);
                        r3 += " [" + keys_str(v) + " ]";
                    }
                    catch (const std::exception& e) {
                        r3 += std::string(" <") + e.what() + ">";
                    }
                }
            }
            alloc_end((std::string(what) + " object kp").c_str());
            std::printf("    %s: deep %s kp %s obj%s\n", what, r1.c_str(), r2.c_str(), r3.c_str());
        };
        std::vector<ObjKey> nkeys;
        for (auto& o : n)
            nkeys.push_back(o.get_key());
        nkeys.push_back(ObjKey(-2));
        std::vector<ObjKey> lkeys;
        for (auto& o : l)
            lkeys.push_back(o.get_key());

        KeyPathArray kp_n = kpa_of("N", {"v", "next.v", "leaf.x", "lst.x", "st.y", "dict.x", "next.next.next.leaf.y",
                                         "parents.w"});
        KeyPathArray kp_n_mixed{{{tn->get_key(), cany}, {tl->get_key(), cx}},
                                {{tn->get_key(), canys}, {tl->get_key(), cx}},
                                {{tn->get_key(), canys}, {tn->get_key(), cv}},
                                {{tn->get_key(), canyset}, {tl->get_key(), cy}},
                                {{tn->get_key(), canydict}, {tl->get_key(), cx}},
                                {{tn->get_key(), canydict}, {tn->get_key(), cw}}};
        auto rel_n_kp = show_related("N kp", tn, kp_n);
        auto rel_n_mixed = show_related("N mixed kp", tn, kp_n_mixed);
        {
            _impl::TransactionChangeInfo info;
            run("nothing", info, none, rel_n, false, tn, nkeys);
        }
        for (int i = 0; i < 12; ++i) {
            _impl::TransactionChangeInfo info;
            info.tables[tl->get_key()].modifications_add(l[i].get_key(), i % 2 ? cy : cx);
            std::string w = "leaf " + std::to_string(i) + (i % 2 ? " y" : " x");
            run(w.c_str(), info, none, rel_n, false, tn, nkeys);
            run((w + " kp").c_str(), info, kp_n, rel_n_kp, true, tn, nkeys);
            run((w + " kp unfiltered").c_str(), info, kp_n, rel_n_kp, false, tn, nkeys);
            run((w + " mixed kp").c_str(), info, kp_n_mixed, rel_n_mixed, true, tn, nkeys);
        }
        for (int i : {0, 1, 2, 3, 4, 5, 6, 7, 15}) {
            _impl::TransactionChangeInfo info;
            info.tables[tn->get_key()].modifications_add(n[i].get_key(), i % 3 ? cv : cw);
            std::string w = "node " + std::to_string(i) + (i % 3 ? " v" : " w");
            run(w.c_str(), info, none, rel_n, false, tn, nkeys);
            run((w + " kp").c_str(), info, kp_n, rel_n_kp, true, tn, nkeys);
            run((w + " mixed kp").c_str(), info, kp_n_mixed, rel_n_mixed, true, tn, nkeys);
            run((w + " parents").c_str(), info, kp_parents, rel_n_parents, true, tn, nkeys);
        }
        {
            _impl::TransactionChangeInfo info;
            info.tables[tn->get_key()].insertions_add(n[3].get_key());
            info.tables[tl->get_key()].insertions_add(l[6].get_key());
            run("inserted", info, kp_n, rel_n_kp, true, tn, nkeys);
            run("inserted mixed", info, kp_n_mixed, rel_n_mixed, true, tn, nkeys);
            run("inserted back", info, kp_back, rel_l_back, true, tl, lkeys);
        }
        for (int i : {0, 5, 7, 15}) {
            _impl::TransactionChangeInfo info;
            info.tables[tn->get_key()].modifications_add(n[i].get_key(), cv);
            std::string w = "back via node " + std::to_string(i);
            run(w.c_str(), info, kp_back, rel_l_back, true, tl, lkeys);
            run((w + " unfiltered").c_str(), info, kp_back, rel_l_back, false, tl, lkeys);
        }
        {
            _impl::TransactionChangeInfo info;
            info.tables[tz->get_key()].modifications_add(ObjKey(0), cz);
            info.tables[tl->get_key()].modifications_add(l[5].get_key(), cx);
            info.tables[tn->get_key()].modifications_add(n[4].get_key(), cw);
            run("several", info, none, rel_n, false, tn, nkeys);
            run("several kp", info, kp_n, rel_n_kp, true, tn, nkeys);
        }
        realm->close();
        holder->close();
    }
    Realm::delete_files(cfg.path);
    rmdir(dir.c_str());
}
#include <realm/object-store/impl/external_commit_helper.hpp>
#include <atomic>
#include <sys/stat.h>

struct CountScheduler final : realm::util::Scheduler {
    std::atomic<int>* count;
    explicit CountScheduler(std::atomic<int>* c)
        : count(c)
    {
    }
    void invoke(realm::util::UniqueFunction<void()>&&) override
    {
        count->fetch_add(1);
    }
    bool is_on_thread() const noexcept override
    {
        return true;
    }
    bool is_same_as(const Scheduler* other) const noexcept override
    {
        return other == this;
    }
    bool can_invoke() const noexcept override
    {
        return false;
    }
};

static void external_commit_helper_checks()
{
    using namespace realm;
    std::printf("external_commit_helper:\n");
    // A fixed directory: the fallback fifo names hash the realm path, and
    // their length reaches the allocation sizes.
    std::string dir = "/tmp/realm-rs-ech-probe";
    std::filesystem::remove_all(dir);
    mkdir(dir.c_str(), 0755);
    auto is_fifo = [](const std::string& p) {
        struct stat st;
        return stat(p.c_str(), &st) == 0 && S_ISFIFO(st.st_mode);
    };
    auto hashed = [](const std::string& d, const std::string& path) {
        return d + "realm_" + std::to_string(std::hash<std::string>()(path)) + ".note";
    };
    // Never opened: the listener's on_change() on it only takes its locks.
    auto coord = _impl::RealmCoordinator::get_coordinator(dir + "/unused.realm");
    std::string old_sys = DBOptions::get_sys_tmp_dir();

    // Next to the realm file; notify_others() drains before writing, so one
    // byte is pending however often it is called.
    RealmConfig ca;
    ca.path = dir + "/a.realm";
    alloc_begin();
    auto* ha = new _impl::ExternalCommitHelper(*coord, ca);
    alloc_end("ctor next to file");
    check(is_fifo(ca.path + ".note"), "ech: fifo next to the realm");
    int rfd = open((ca.path + ".note").c_str(), O_RDONLY | O_NONBLOCK);
    ha->notify_others();
    ha->notify_others();
    ha->notify_others();
    char buf[16];
    ssize_t n = read(rfd, buf, sizeof(buf));
    std::printf("    pending after 3 notifies: %zd\n", n);
    close(rfd);

    // The fifo path is taken by a directory: fall back to
    // fifo_files_fallback_path (without and with a trailing slash).
    mkdir((dir + "/b.realm.note").c_str(), 0755);
    mkdir((dir + "/fallback-dir").c_str(), 0755);
    RealmConfig cb;
    cb.path = dir + "/b.realm";
    cb.fifo_files_fallback_path = dir + "/fallback-dir";
    alloc_begin();
    auto* hb = new _impl::ExternalCommitHelper(*coord, cb);
    alloc_end("ctor fallback");
    check(is_fifo(hashed(dir + "/fallback-dir/", cb.path)), "ech: fifo in fallback dir");
    delete hb;
    remove(hashed(dir + "/fallback-dir/", cb.path).c_str());
    cb.fifo_files_fallback_path = dir + "/fallback-dir/";
    alloc_begin();
    hb = new _impl::ExternalCommitHelper(*coord, cb);
    alloc_end("ctor fallback slash");
    check(is_fifo(hashed(dir + "/fallback-dir/", cb.path)), "ech: fifo in fallback dir/");

    // Both the realm's directory and the fallback fail: sys_tmp_dir.
    mkdir((dir + "/c.realm.note").c_str(), 0755);
    mkdir((dir + "/sys").c_str(), 0755);
    RealmConfig cc;
    cc.path = dir + "/c.realm";
    cc.fifo_files_fallback_path = dir + "/no-such-dir";
    DBOptions::set_sys_tmp_dir(dir + "/sys");
    alloc_begin();
    auto* hc = new _impl::ExternalCommitHelper(*coord, cc);
    alloc_end("ctor sys_tmp_dir");
    check(is_fifo(hashed(dir + "/sys/", cc.path)), "ech: fifo in sys_tmp_dir");

    // Nothing works: the last attempt throws.
    auto expect_throw = [&](const char* what, const RealmConfig& cfg) {
        alloc_begin();
        try {
            _impl::ExternalCommitHelper h(*coord, cfg);
            alloc_end(what);
            check(false, "ech: constructor should throw");
        }
        catch (const std::exception& e) {
            alloc_end(what);
            std::string m = e.what();
            for (size_t i; (i = m.find(dir)) != std::string::npos;)
                m.replace(i, dir.size(), "DIR");
            std::printf("    %s: %s\n", what, m.c_str());
        }
    };
    DBOptions::set_sys_tmp_dir("");
    RealmConfig cd;
    cd.path = dir + "/c.realm";
    expect_throw("no fallback", cd);
    DBOptions::set_sys_tmp_dir(dir + "/no-such-sys");
    expect_throw("missing sys_tmp_dir", cd);
    DBOptions::set_sys_tmp_dir(old_sys);

    alloc_begin();
    delete hc;
    delete hb;
    delete ha;
    alloc_end("dtors");

    // End to end: a commit through one Realm wakes the listener thread,
    // which runs on_change() and hands the other Realm's scheduler a
    // notification.
    {
        std::atomic<int> count{0};
        RealmConfig cfg;
        cfg.path = dir + "/e.realm";
        cfg.schema = Schema{{"A", {{"v", PropertyType::Int}}}};
        cfg.schema_version = 0;
        cfg.scheduler = std::make_shared<CountScheduler>(&count);
        auto watcher = Realm::get_shared_realm(cfg);
        RealmConfig cfg2 = cfg;
        cfg2.scheduler = util::Scheduler::make_dummy();
        auto writer = Realm::get_shared_realm(cfg2);
        watcher->read_group();
        int before = count.load();
        writer->begin_transaction();
        writer->read_group().get_table("class_A")->create_object();
        writer->commit_transaction();
        for (int i = 0; i < 500 && count.load() == before; ++i)
            usleep(10000);
        check(count.load() > before, "ech: listener delivered a commit notification");
        std::printf("    listener delivered: %s\n", count.load() > before ? "yes" : "no");
    }
    std::filesystem::remove_all(dir);
}

#include <realm/object-store/impl/collection_change_builder.hpp>

static std::string ccb_set(const realm::IndexSet& s)
{
    std::string r = "[";
    for (auto range : s)
        r += std::to_string(range.first) + "-" + std::to_string(range.second) + " ";
    return r + "]";
}

static void ccb_print(const char* what, const realm::CollectionChangeSet& c)
{
    std::printf("    %s: del %s ins %s mod %s modnew %s moves", what, ccb_set(c.deletions).c_str(),
                ccb_set(c.insertions).c_str(), ccb_set(c.modifications).c_str(),
                ccb_set(c.modifications_new).c_str());
    for (auto& m : c.moves)
        std::printf(" %zu>%zu", m.from, m.to);
    std::printf(" root %d cleared %d cols", int(c.collection_root_was_deleted), int(c.collection_was_cleared));
    for (auto& col : c.columns)
        std::printf(" %lld:%s", (long long)col.first, ccb_set(col.second).c_str());
    std::printf("\n");
}

#include <realm/object-store/util/uuid.hpp>

// util/uuid.cpp seeds a function-local std::mt19937 from std::random_device.
// While g_fake_random_device is set, the probe supplies the device's words
// (an LCG), so both stacks seed the engine identically and every UUID they
// draw can be compared. Otherwise the real libstdc++ member runs.
static bool g_fake_random_device = false;
static uint32_t g_fake_rd_state = 0x2545f491u;
static unsigned g_fake_rd_calls = 0;
extern "C" unsigned int _ZNSt13random_device9_M_getvalEv(void* self)
{
    if (g_fake_random_device) {
        ++g_fake_rd_calls;
        g_fake_rd_state = g_fake_rd_state * 1103515245u + 12345u;
        return g_fake_rd_state ^ (g_fake_rd_state >> 13);
    }
    using F = unsigned int (*)(void*);
    static F next = reinterpret_cast<F>(dlsym(RTLD_NEXT, "_ZNSt13random_device9_M_getvalEv"));
    return next(self);
}

// object.cpp: realm::Object construction, copy/move, freeze, the attachment
// and setter checks, the CreatePolicy constants and the six exception
// classes the unit defines.
// Object::property_for_name is private: reach it through the explicit
// instantiation access rule.
using ObjectPropForName = const realm::Property& (realm::Object::*)(realm::StringData) const;
template <ObjectPropForName M>
struct ObjectPropForNameRob {
    friend ObjectPropForName object_prop_for_name_ptr() { return M; }
};
ObjectPropForName object_prop_for_name_ptr();
template struct ObjectPropForNameRob<&realm::Object::property_for_name>;
using ObjectValidateSetter = void (realm::Object::*)(const realm::Property&) const;
template <ObjectValidateSetter M>
struct ObjectValidateSetterRob {
    friend ObjectValidateSetter object_validate_setter_ptr() { return M; }
};
ObjectValidateSetter object_validate_setter_ptr();
template struct ObjectValidateSetterRob<&realm::Object::validate_property_for_setter>;
using ObjectSchemaMember = const realm::ObjectSchema* realm::Object::*;
template <ObjectSchemaMember M>
struct ObjectSchemaMemberRob {
    friend ObjectSchemaMember object_schema_member_ptr() { return M; }
};
ObjectSchemaMember object_schema_member_ptr();
template struct ObjectSchemaMemberRob<&realm::Object::m_object_schema>;

template <typename E>
static void object_exc_report(const char* what, const E& e)
{
    std::printf("    %s: code %d what \"%s\"\n", what, int(e.code()), e.what());
}

static void object_print(const char* what, const realm::Object& o)
{
    std::printf("    %s: valid %d key %lld schema %s realm %d frozen %d\n", what, int(o.get_obj().is_valid()),
                (long long)o.get_obj().get_key().value, o.is_valid() ? o.get_object_schema().name.c_str() : "-",
                int(bool(o.get_realm())), o.get_realm() ? int(o.is_frozen()) : -1);
}

static void object_checks()
{
    using namespace realm;
    std::printf("object:\n");
    std::printf("    policies: skip %d%d%d%d force %d%d%d%d all %d%d%d%d modified %d%d%d%d link %d%d%d%d\n",
                CreatePolicy::Skip.create, CreatePolicy::Skip.copy, CreatePolicy::Skip.update, CreatePolicy::Skip.diff,
                CreatePolicy::ForceCreate.create, CreatePolicy::ForceCreate.copy, CreatePolicy::ForceCreate.update,
                CreatePolicy::ForceCreate.diff, CreatePolicy::UpdateAll.create, CreatePolicy::UpdateAll.copy,
                CreatePolicy::UpdateAll.update, CreatePolicy::UpdateAll.diff, CreatePolicy::UpdateModified.create,
                CreatePolicy::UpdateModified.copy, CreatePolicy::UpdateModified.update,
                CreatePolicy::UpdateModified.diff, CreatePolicy::SetLink.create, CreatePolicy::SetLink.copy,
                CreatePolicy::SetLink.update, CreatePolicy::SetLink.diff);

    // Each exception with short (SSO) and long (heap) arguments; the
    // InvalidatedObject message grows past its reservation at every length.
    for (std::string ty : {"A", "Short", "ElevenChars", "FourteenChars!", "ExactlyFifteen!", "TypeWithAName24Chars____",
                           "AVeryLongObjectTypeNameThatNeedsTheHeap"}) {
        std::string prop = ty.size() > 10 ? "a_property_name_on_the_heap" : "p";
        alloc_begin();
        {
            InvalidatedObjectException e(ty);
            object_exc_report("invalidated", e);
            std::printf("      object_type %s\n", e.object_type.c_str());
        }
        alloc_end("invalidated");
        alloc_begin();
        {
            InvalidPropertyException e(ty, prop);
            object_exc_report("invalid property", e);
            std::printf("      %s.%s\n", e.object_type.c_str(), e.property_name.c_str());
            MissingPropertyValueException e2(ty, prop);
            object_exc_report("missing value", e2);
            MissingPrimaryKeyException e3(ty);
            object_exc_report("missing pk", e3);
            std::printf("      %s\n", e3.object_type.c_str());
            ReadOnlyPropertyException e4(ty, prop);
            object_exc_report("read only", e4);
            ModifyPrimaryKeyException e5(ty, prop);
            object_exc_report("modify pk", e5);
            std::printf("      %s.%s\n", e5.object_type.c_str(), e5.property_name.c_str());
        }
        alloc_end("format exceptions");
    }
    // Thrown and caught through each base: the D0/D1 destructors and typeinfo.
    alloc_begin();
    try {
        throw MissingPropertyValueException("ThrownType", "thrown_property_name_long");
    }
    catch (const LogicError& e) {
        std::printf("    caught as LogicError: %s\n", e.what());
    }
    try {
        throw ReadOnlyPropertyException("T", "p");
    }
    catch (const ReadOnlyPropertyException& e) {
        std::printf("    caught as ReadOnly: %s.%s\n", e.object_type.c_str(), e.property_name.c_str());
    }
    {
        auto* heap = new InvalidPropertyException("HeapType", "heap_property_name_long");
        std::unique_ptr<Exception> owner(heap);
        std::printf("    heap: %s\n", owner->what());
    }
    alloc_end("throw/catch/delete");

    char tmpl[] = "/tmp/robjXXXXXX";
    std::string dir = mkdtemp(tmpl);
    RealmConfig cfg;
    cfg.path = dir + "/obj.realm";
    cfg.schema = Schema{
        {"Person",
         {{"id", PropertyType::Int, Property::IsPrimary{true}},
          {"name", PropertyType::String},
          {"pet", PropertyType::Object | PropertyType::Nullable, "Pet"}}},
        {"Pet", {{"kind", PropertyType::String}}},
    };
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    {
        auto realm = Realm::get_shared_realm(cfg);
        RealmConfig cfg2 = cfg;
        cfg2.scheduler = util::Scheduler::make_dummy();
        auto holder = Realm::get_shared_realm(cfg2);
        auto& group = realm->read_group();
        TableRef tp = group.get_table("class_Person");
        TableRef tq = group.get_table("class_Pet");
        ColKey cname = tp->get_column_key("name"), cpet = tp->get_column_key("pet");
        realm->begin_transaction();
        Obj q1 = tq->create_object().set(tq->get_column_key("kind"), "cat");
        Obj p1 = tp->create_object_with_primary_key(1).set(cname, "one").set(cpet, q1.get_key());
        Obj p2 = tp->create_object_with_primary_key(2).set(cname, "two");
        Obj p3 = tp->create_object_with_primary_key(3).set(cname, "three");
        realm->commit_transaction();
        const ObjectSchema& person = *realm->schema().find("Person");

        alloc_begin();
        Object d;
        object_print("default", d);
        Object a(realm, p1);
        object_print("from obj", a);
        Object b(realm, "Person", p2.get_key());
        object_print("by type+key", b);
        Object c(realm, "Person", size_t(2));
        object_print("by type+index", c);
        Object l(realm, ObjLink(tq->get_key(), q1.get_key()));
        object_print("by link", l);
        Object s(realm, person, p3, p1, cpet);
        object_print("schema+parent", s);
        Object detached(realm, Obj());
        std::printf("    detached schema null: %d\n", int(detached.*object_schema_member_ptr() == nullptr));
        alloc_end("constructors");
        std::printf("    realm use count: %ld\n", realm.use_count());

        // A notifier on `a`: copies drop it, moves carry it, assignment resets.
        auto cb = [](CollectionChangeSet) {};
        NotificationToken tok = a.add_notification_callback(cb);
        alloc_begin();
        {
            Object copy(a);
            object_print("copy", copy);
            Object moved(std::move(copy));
            object_print("moved", moved);
            object_print("moved-from", copy);
            Object assigned;
            assigned = a;
            object_print("copy assigned", assigned);
            assigned = std::move(moved);
            object_print("move assigned", assigned);
            assigned = assigned;
            object_print("self assigned", assigned);
        }
        alloc_end("copy/move");
        std::printf("    realm use count: %ld\n", realm.use_count());
        alloc_begin();
        {
            Object taker(realm, p3);
            NotificationToken tok2 = taker.add_notification_callback(cb);
            Object other(realm, p2);
            other = std::move(taker);
            object_print("took notifier", other);
            Object reset_by_copy(realm, p2);
            NotificationToken tok3 = reset_by_copy.add_notification_callback(cb);
            reset_by_copy = b;
            object_print("reset by copy", reset_by_copy);
            // A reset handle makes the next callback build a fresh notifier.
            NotificationToken tok4 = reset_by_copy.add_notification_callback(cb);
        }
        alloc_end("notifier handles");

        // freeze: the frozen realm and its import of the object.
        {
            auto frozen = realm->freeze();
            std::printf("    use_count before freeze %ld\n", long(frozen.use_count()));
            Object f = a.freeze(frozen);
            std::printf("    use_count after freeze %ld\n", long(frozen.use_count()));
            object_print("frozen", f);
            std::printf("    source frozen %d\n", int(a.is_frozen()));
        }

        // Checks: property lookup, setter validation and attachment.
        alloc_begin();
        std::printf("    property name: %s\n", (a.*object_prop_for_name_ptr())("name").name.c_str());
        for (const char* missing : {"nope", "a_missing_property_with_a_long_name"}) {
            try {
                (a.*object_prop_for_name_ptr())(missing);
            }
            catch (const InvalidPropertyException& e) {
                object_exc_report("property_for_name", e);
            }
        }
        alloc_end("property_for_name");
        alloc_begin();
        const Property& pk = *person.property_for_name("id");
        const Property& name = *person.property_for_name("name");
        try {
            (a.*object_validate_setter_ptr())(name);
        }
        catch (const std::exception& e) {
            std::printf("    setter outside write: %s\n", e.what());
        }
        realm->begin_transaction();
        (a.*object_validate_setter_ptr())(name);
        std::printf("    setter in write ok\n");
        try {
            (a.*object_validate_setter_ptr())(pk);
        }
        catch (const ModifyPrimaryKeyException& e) {
            object_exc_report("setter on pk", e);
        }
        tp->remove_object(p3.get_key());
        try {
            s.verify_attached();
        }
        catch (const InvalidatedObjectException& e) {
            object_exc_report("verify_attached", e);
        }
        try {
            (s.*object_validate_setter_ptr())(name);
        }
        catch (const InvalidatedObjectException& e) {
            object_exc_report("setter on deleted", e);
        }
        realm->cancel_transaction();
        alloc_end("checks");
        a.verify_attached();
        std::printf("    attached ok\n");
        tok = {};
    }
    util::try_remove_dir_recursive(dir);
}

// ---- object-store/schema.cpp --------------------------------------------------
#include <realm/object-store/object_store.hpp>
// Schema is a name-sorted std::vector<ObjectSchema>. The checks print the
// sorted order, every find, validation messages (hash-set iteration order
// included) and compare() results, with the allocation sequence of each
// operation.
// Schema derives privately from std::vector<ObjectSchema>; a C-style cast
// reaches the base (reserve, capacity, element access).
static std::vector<realm::ObjectSchema>& schema_vec(const realm::Schema& s)
{
    return (std::vector<realm::ObjectSchema>&)const_cast<realm::Schema&>(s);
}

static void schema_print_names(const char* what, const realm::Schema& s)
{
    std::printf("    %s:", what);
    for (auto& o : s)
        std::printf(" %s(%zu,%zu,%zu)", o.name.c_str(), o.name.capacity(), o.persisted_properties.size(),
                    o.persisted_properties.capacity());
    std::printf("\n");
}

static realm::ObjectSchema schema_type(std::string name, size_t props, bool long_names = false)
{
    using namespace realm;
    ObjectSchema os(name, {});
    for (size_t i = 0; i < props; ++i) {
        std::string pn = (long_names ? "a_property_with_a_long_name_" : "p") + std::to_string(i);
        os.persisted_properties.push_back(Property(pn, PropertyType::Int));
    }
    os.primary_key = props > 2 ? "pk_name_that_is_long_enough" : "";
    os.alias = props % 2 ? "alias_heap_string_for_this_type" : "al";
    return os;
}

struct SchemaChangePrinter {
    std::string& out;
    static std::string n(const realm::ObjectSchema* o)
    {
        return o ? o->name : "-";
    }
    static std::string p(const realm::Property* pr)
    {
        return pr ? pr->name : "-";
    }
    void operator()(realm::schema_change::AddTable v)
    {
        out += "AddTable(" + n(v.object) + ") ";
    }
    void operator()(realm::schema_change::RemoveTable v)
    {
        out += "RemoveTable(" + n(v.object) + ") ";
    }
    void operator()(realm::schema_change::ChangeTableType v)
    {
        out += "ChangeTableType(" + n(v.object) + "," + std::to_string(int(*v.old_table_type)) + "," +
               std::to_string(int(*v.new_table_type)) + ") ";
    }
    void operator()(realm::schema_change::AddInitialProperties v)
    {
        out += "AddInitialProperties(" + n(v.object) + ") ";
    }
    void operator()(realm::schema_change::AddProperty v)
    {
        out += "AddProperty(" + n(v.object) + "," + p(v.property) + ") ";
    }
    void operator()(realm::schema_change::RemoveProperty v)
    {
        out += "RemoveProperty(" + n(v.object) + "," + p(v.property) + ") ";
    }
    void operator()(realm::schema_change::ChangePropertyType v)
    {
        out += "ChangePropertyType(" + n(v.object) + "," + p(v.old_property) + "," + p(v.new_property) + ") ";
    }
    void operator()(realm::schema_change::MakePropertyNullable v)
    {
        out += "MakePropertyNullable(" + n(v.object) + "," + p(v.property) + ") ";
    }
    void operator()(realm::schema_change::MakePropertyRequired v)
    {
        out += "MakePropertyRequired(" + n(v.object) + "," + p(v.property) + ") ";
    }
    void operator()(realm::schema_change::AddIndex v)
    {
        out += "AddIndex(" + n(v.object) + "," + p(v.property) + "," + std::to_string(int(v.type)) + ") ";
    }
    void operator()(realm::schema_change::RemoveIndex v)
    {
        out += "RemoveIndex(" + n(v.object) + "," + p(v.property) + ") ";
    }
    void operator()(realm::schema_change::ChangePrimaryKey v)
    {
        out += "ChangePrimaryKey(" + n(v.object) + "," + p(v.property) + ") ";
    }
};

static void schema_print_changes(const char* what, const std::vector<realm::SchemaChange>& changes)
{
    std::string out;
    for (auto& c : changes)
        c.visit(SchemaChangePrinter{out});
    std::printf("    %s [%zu cap %zu]: %s\n", what, changes.size(), changes.capacity(), out.c_str());
}

static void schema_validate_report(const char* what, const realm::Schema& s, realm::SchemaValidationMode mode)
{
    alloc_begin();
    try {
        s.validate(mode);
        alloc_end(what);
        std::printf("    %s: valid\n", what);
    }
    catch (const realm::SchemaValidationException& e) {
        alloc_end(what);
        std::printf("    %s: %s\n", what, e.what());
    }
}

// object_schema.cpp: ObjectSchema construction (init lists and from a
// table), lookups, operator==, operator<< of ObjectType and validate() with
// the allocation sequence of each.
static void object_schema_print(const char* what, const realm::ObjectSchema& os)
{
    std::printf("    %s: name=%s(%zu) pk=%s(%zu) alias=%s(%zu) key=%u type=%d persisted[%zu cap %zu]:", what,
                os.name.c_str(), os.name.capacity(), os.primary_key.c_str(), os.primary_key.capacity(),
                os.alias.c_str(), os.alias.capacity(), os.table_key.value, int(os.table_type),
                os.persisted_properties.size(), os.persisted_properties.capacity());
    for (auto& p : os.persisted_properties)
        std::printf(" %s(%zu)/%d/%s(%zu)/%d%d%d/%llx", p.name.c_str(), p.name.capacity(), int(p.type),
                    p.object_type.c_str(), p.object_type.capacity(), int(bool(p.is_primary)),
                    int(bool(p.is_indexed)), int(bool(p.is_fulltext_indexed)),
                    (unsigned long long)p.column_key.value);
    std::printf(" computed[%zu cap %zu]\n", os.computed_properties.size(), os.computed_properties.capacity());
}

static void object_schema_validate_report(const char* what, const realm::ObjectSchema& os, const realm::Schema& s,
                                          realm::SchemaValidationMode mode, size_t reserve)
{
    std::vector<realm::ObjectSchemaValidationException> errors;
    errors.reserve(reserve);
    alloc_begin();
    os.validate(s, errors, mode);
    alloc_end(what);
    std::printf("    %s [%zu cap %zu]\n", what, errors.size(), errors.capacity());
    for (auto& e : errors)
        std::printf("      %s (%zu)\n", e.m_message.c_str(), e.m_message.capacity());
}

static void object_schema_checks()
{
    using namespace realm;
    using OT = ObjectSchema::ObjectType;
    std::printf("object_schema:\n");

    Property pk("identifier_that_is_long", PropertyType::String, Property::IsPrimary{true});
    Property aliased("x", PropertyType::Int, Property::IsPrimary{false}, Property::IsIndexed{false},
                     "public_alias_long_enough_for_heap");
    {
        alloc_begin();
        ObjectSchema d;
        alloc_end("default");
        object_schema_print("default", d);
        alloc_begin();
        ObjectSchema a("TypeNameThatIsLongEnough", {{"a", PropertyType::Int}, pk, aliased});
        alloc_end("name+persisted");
        object_schema_print("a", a);
        alloc_begin();
        ObjectSchema b("Emb", OT::Embedded, {aliased, {"b", PropertyType::Int, Property::IsPrimary{true}}});
        alloc_end("typed");
        object_schema_print("b", b);
        alloc_begin();
        ObjectSchema c("C", {pk}, {{"computed_property_long_name", PropertyType::LinkingObjects | PropertyType::Array,
                                    "C", "origin"}},
                       "an_alias_that_needs_the_heap_storage");
        alloc_end("lists+alias");
        object_schema_print("c", c);
        std::printf("    c alias %s(%zu)\n", c.alias.c_str(), c.alias.capacity());
        alloc_begin();
        ObjectSchema e("Asym", OT::TopLevelAsymmetric, {{"a", PropertyType::Int}}, {}, "short");
        alloc_end("typed+lists+alias");
        object_schema_print("e", e);
        alloc_begin();
        { ObjectSchema tmp = a; }
        alloc_end("copy+destroy");

        // Lookups
        auto show = [](const char* what, const Property* p) {
            std::printf("    %s: %s\n", what, p ? p->name.c_str() : "null");
        };
        const ObjectSchema& ca = a;
        show("for_name a", a.property_for_name("a"));
        show("for_name pk", ca.property_for_name("identifier_that_is_long"));
        show("for_name null", ca.property_for_name(StringData()));
        show("for_name empty", ca.property_for_name(""));
        show("for_public_name alias", a.property_for_public_name("public_alias_long_enough_for_heap"));
        show("for_public_name x (aliased)", ca.property_for_public_name("x"));
        show("for_public_name a", ca.property_for_public_name("a"));
        show("for_public_name null", ca.property_for_public_name(StringData()));
        show("computed for_name", c.property_for_name("computed_property_long_name"));
        show("computed for_public_name", c.property_for_public_name("computed_property_long_name"));
        ObjectSchema cp("CP", {}, {aliased});
        show("computed public alias", cp.property_for_public_name("public_alias_long_enough_for_heap"));
        show("computed public internal", cp.property_for_public_name("x"));
        show("primary_key_property", a.primary_key_property());
        std::printf("    is_computed: %d %d %d\n", int(c.property_is_computed(c.computed_properties[0])),
                    int(c.property_is_computed(c.persisted_properties[0])),
                    int(c.property_is_computed(Property("computed_property_long_name",
                                                        PropertyType::LinkingObjects | PropertyType::Array, "C",
                                                        "other"))));

        // operator==
        ObjectSchema a2 = a;
        std::printf("    ==: %d", int(a == a2));
        a2.alias = "different";
        a2.table_key = TableKey(3);
        std::printf(" %d", int(a == a2));
        a2.persisted_properties[0].column_key = ColKey(5);
        a2.persisted_properties[0].public_name = "pub";
        std::printf(" %d", int(a == a2));
        a2.persisted_properties[0].type = PropertyType::Int | PropertyType::Nullable;
        std::printf(" %d", int(a == a2));
        a2 = a;
        a2.persisted_properties[1].is_indexed = true;
        std::printf(" %d", int(a == a2));
        a2 = a;
        a2.primary_key = "a";
        std::printf(" %d", int(a == a2));
        a2 = a;
        a2.table_type = OT::Embedded;
        std::printf(" %d", int(a == a2));
        a2 = a;
        a2.computed_properties.push_back(aliased);
        std::printf(" %d\n", int(a == a2));

        // operator<<(ostream, ObjectType)
        std::ostringstream ss;
        ss << OT::TopLevel << "," << OT::Embedded << "," << OT::TopLevelAsymmetric << "," << OT(7) << ",";
        ss.width(4);
        ss << OT(65);
        std::printf("    types: %s\n", ss.str().c_str());
    }

    // From a group's table: every column type, collections, indexes and
    // links, long names.
    {
        Group g;
        auto target = g.add_table_with_primary_key("class_Target", type_String, "the_primary_key_column");
        auto t = g.add_table("class_SourceTableWithALongName");
        t->add_column(type_Int, "i");
        t->add_column(type_Int, "nullable_int_column", true);
        t->add_column(type_Bool, "b");
        t->add_column(type_String, "indexed_string_column");
        t->add_column(type_String, "fts");
        t->add_column(type_Binary, "bin");
        t->add_column(type_Timestamp, "ts", true);
        t->add_column(type_Float, "f");
        t->add_column(type_Double, "d");
        t->add_column(type_Decimal, "dec");
        t->add_column(type_ObjectId, "oid");
        t->add_column(type_UUID, "uuid");
        t->add_column(type_Mixed, "mixed", true);
        t->add_column_list(type_Int, "int_list");
        t->add_column_set(type_String, "string_set");
        t->add_column_dictionary(type_Double, "a_dictionary_of_doubles");
        t->add_column(*target, "link_to_target");
        t->add_column_list(*target, "links");
        t->add_column_dictionary(*target, "link_dict");
        t->add_search_index(t->get_column_key("indexed_string_column"));
        t->add_search_index(t->get_column_key("fts"), IndexType::Fulltext);
        t->add_search_index(t->get_column_key("i"));
        auto emb = g.add_table("class_EmbeddedTypeName", Table::Type::Embedded);
        emb->add_column(type_Int, "v");
        t->add_column(*emb, "embedded");

        alloc_begin();
        ObjectSchema s1(g, "SourceTableWithALongName", t->get_key());
        alloc_end("from table key");
        object_schema_print("from key", s1);
        alloc_begin();
        ObjectSchema s2(g, "Target", TableKey());
        alloc_end("from name");
        object_schema_print("from name", s2);
        alloc_begin();
        ObjectSchema s3(g, "EmbeddedTypeName", TableKey());
        alloc_end("embedded from name");
        object_schema_print("embedded", s3);
        alloc_begin();
        try {
            ObjectSchema s4(g, "MissingTypeWithAVeryLongName", TableKey());
            std::printf("    missing: no throw\n");
        }
        catch (const std::exception& e) {
            std::printf("    missing threw: %s\n", e.what());
        }
        alloc_end("missing type");
        alloc_begin();
        try {
            ObjectSchema s5(g, "Bad", TableKey(12345));
            std::printf("    bad key: no throw\n");
        }
        catch (const std::exception& e) {
            std::printf("    bad key threw: %s\n", e.what());
        }
        alloc_end("bad key");
    }

    // validate: every message, in place and through reallocation.
    {
        Schema s({ObjectSchema("Target", {{"id", PropertyType::Int, Property::IsPrimary{true}}}),
                  ObjectSchema("EmbeddedTarget", OT::Embedded, {{"v", PropertyType::Int}}),
                  ObjectSchema("AsymmetricTarget", OT::TopLevelAsymmetric, {{"_id", PropertyType::Int, Property::IsPrimary{true}}}),
                  ObjectSchema("Origin", {{"to_bad", PropertyType::Object | PropertyType::Nullable, "Bad"},
                                          {"not_a_link", PropertyType::Int},
                                          {"to_target", PropertyType::Object | PropertyType::Nullable, "Target"}})});
        ObjectSchema bad("Bad", {
            {"lo_not_array", PropertyType::LinkingObjects, "Origin", "to_bad"},
            {"nullable_list_of_links", PropertyType::Object | PropertyType::Array | PropertyType::Nullable, "Target"},
            {"required_link", PropertyType::Object, "Target"},
            {"required_mixed", PropertyType::Mixed},
            Property("double_pk", PropertyType::Double, Property::IsPrimary{true}),
            Property("second_pk_with_long_name", PropertyType::Int, Property::IsPrimary{true}),
            Property("indexed_double", PropertyType::Double, Property::IsPrimary{false}, Property::IsIndexed{true}),
            Property("indexed_list", PropertyType::Int | PropertyType::Array, Property::IsPrimary{false}, Property::IsIndexed{true}),
            Property("indexed_string_list", PropertyType::String | PropertyType::Array, Property::IsPrimary{false}, Property::IsIndexed{true}),
            {"origin_on_int", PropertyType::Int, "", "some_origin"},
            {"lo_without_origin", PropertyType::LinkingObjects | PropertyType::Array, "Origin", ""},
            {"dict_with_object_type", PropertyType::String | PropertyType::Dictionary, "Target"},
            {"int_with_object_type", PropertyType::Int, "Target"},
            {"set_with_object_type", PropertyType::Date | PropertyType::Set, "Target"},
            {"array_with_object_type", PropertyType::Int | PropertyType::Array, "Target"},
            {"unknown", PropertyType::Object | PropertyType::Nullable, "NoSuchTypeWithALongName"},
            {"set_of_embedded", PropertyType::Object | PropertyType::Set, "EmbeddedTarget"},
            {"to_asym", PropertyType::Object | PropertyType::Nullable, "AsymmetricTarget"},
            {"lo_missing_origin", PropertyType::LinkingObjects | PropertyType::Array, "Origin", "nope"},
            {"lo_origin_not_link", PropertyType::LinkingObjects | PropertyType::Array, "Origin", "not_a_link"},
            {"lo_origin_elsewhere", PropertyType::LinkingObjects | PropertyType::Array, "Origin", "to_target"},
            {"lo_ok", PropertyType::LinkingObjects | PropertyType::Array, "Origin", "to_bad"},
            {"dup", PropertyType::Int},
            {"dup", PropertyType::Int},
            {"dup", PropertyType::Int},
            Property("p1", PropertyType::Int, Property::IsPrimary{false}, Property::IsIndexed{false}, "same_alias"),
            Property("p2", PropertyType::Int, Property::IsPrimary{false}, Property::IsIndexed{false}, "same_alias"),
            Property("p3", PropertyType::Int, Property::IsPrimary{false}, Property::IsIndexed{false}, "dup"),
            Property("p4", PropertyType::Int, Property::IsPrimary{false}, Property::IsIndexed{false}, "p1"),
        });
        for (size_t r : {0, 3, 64})
            object_schema_validate_report(r == 0 ? "bad, empty" : r == 3 ? "bad, reserve 3" : "bad, reserve 64", bad, s,
                                          SchemaValidationMode::Basic, r);

        ObjectSchema missing_pk("MissingPk", {{"a", PropertyType::Int}});
        missing_pk.primary_key = "not_there";
        object_schema_validate_report("missing pk", missing_pk, s, SchemaValidationMode::Basic, 0);
        ObjectSchema emb_pk("EmbPk", OT::Embedded, {{"id", PropertyType::Int, Property::IsPrimary{true}}});
        emb_pk.primary_key = "id";
        object_schema_validate_report("embedded pk", emb_pk, s, SchemaValidationMode::Basic, 0);
        ObjectSchema no_pk("NoPkTypeWithALongName", {{"a", PropertyType::Int}});
        ObjectSchema wrong_pk("WrongPk", {{"id", PropertyType::Int, Property::IsPrimary{true}}});
        wrong_pk.primary_key = "id";
        ObjectSchema asym("AsymmetricTarget", OT::TopLevelAsymmetric, {{"_id", PropertyType::Int, Property::IsPrimary{true}}});
        asym.primary_key = "_id";
        ObjectSchema computed("Computed", {{"a", PropertyType::Int}},
                              {{"back", PropertyType::LinkingObjects | PropertyType::Array, "Origin", "to_bad"},
                               Property("c", PropertyType::Int, Property::IsPrimary{false}, Property::IsIndexed{false}, "a")});
        for (auto mode : {SchemaValidationMode::Basic, SchemaValidationMode::SyncPBS, SchemaValidationMode::SyncFLX,
                          SchemaValidationMode(SchemaValidationMode::SyncPBS | SchemaValidationMode::SyncFLX)}) {
            std::string m = "mode " + std::to_string(int(mode));
            object_schema_validate_report((m + " no pk").c_str(), no_pk, s, mode, 1);
            object_schema_validate_report((m + " wrong pk").c_str(), wrong_pk, s, mode, 0);
            object_schema_validate_report((m + " asym").c_str(), asym, s, mode, 0);
            object_schema_validate_report((m + " emb").c_str(), emb_pk, s, mode, 2);
        }
        object_schema_validate_report("computed", computed, s, SchemaValidationMode::Basic, 0);
        object_schema_validate_report("valid", s.find("Origin") == s.end() ? bad : *s.find("Target"), s,
                                      SchemaValidationMode::Basic, 0);
    }
}

static void schema_checks()
{
    using namespace realm;
    std::printf("schema:\n");

    // Sorting: below and above the insertion-sort threshold, with SSO and
    // heap names, duplicates and a reverse run (introsort partitions).
    std::vector<std::string> names;
    for (int i = 0; i < 40; ++i) {
        int k = (i * 17 + 5) % 40;
        std::string nm = (k % 3 == 0 ? "AVeryLongTypeNameOnTheHeap_" : "T") + std::to_string(k);
        names.push_back(nm);
    }
    names.push_back("T7");
    names.push_back("AVeryLongTypeNameOnTheHeap_9");
    {
        alloc_begin();
        Schema small({schema_type("Zebra", 1), schema_type("Apple", 3, true), schema_type("Mango_long_type_name", 0),
                      schema_type("Banana", 2)});
        alloc_end("init list (4)");
        schema_print_names("small", small);
    }
    std::vector<ObjectSchema> types;
    for (size_t i = 0; i < names.size(); ++i)
        types.push_back(schema_type(names[i], i % 5, i % 2));
    alloc_begin();
    Schema big(types);
    alloc_end("vector ctor (42)");
    schema_print_names("big", big);
    {
        std::vector<ObjectSchema> rev;
        for (int i = 30; i > 0; --i)
            rev.push_back(schema_type("R" + std::string(size_t(i % 20), 'x') + std::to_string(i), 1));
        for (int i = 0; i < 30; ++i)
            rev.push_back(schema_type("Q" + std::to_string(i * 7 % 30), 0));
        alloc_begin();
        Schema r(std::move(rev));
        alloc_end("vector ctor (60)");
        schema_print_names("reverse", r);
    }

    // Copy, move and assignment (larger, smaller and partial targets).
    {
        alloc_begin();
        Schema c(big);
        alloc_end("copy");
        std::printf("    copy equal %d\n", int(c == big));
        Schema small({schema_type("A", 1), schema_type("B", 4, true)});
        alloc_begin();
        small = big;
        alloc_end("assign grow");
        std::printf("    assigned equal %d\n", int(small == big));
        Schema three({schema_type("Apple", 5, true), schema_type("Banana", 0), schema_type("Cherry_has_heap_name", 2)});
        alloc_begin();
        c = three;
        alloc_end("assign shrink");
        schema_print_names("shrunk", c);
        Schema five({schema_type("A", 1), schema_type("B", 2), schema_type("C", 3), schema_type("D", 4),
                     schema_type("E", 0)});
        schema_vec(five).reserve(10);
        alloc_begin();
        five = c;
        alloc_end("assign within capacity, fewer");
        alloc_begin();
        c = big;
        five = c;
        alloc_end("assign grow again");
        Schema part({schema_type("X", 1)});
        schema_vec(part).reserve(8);
        alloc_begin();
        part = three;
        alloc_end("assign partial");
        schema_print_names("partial", part);
        alloc_begin();
        part = part;
        Schema m(std::move(part));
        Schema m2;
        m2 = std::move(m);
        m2 = std::move(c);
        alloc_end("move");
        std::printf("    moved sizes %zu %zu %zu\n", m.size(), m2.size(), part.size());
        std::printf("    equal: %d %d\n", int(m2 == big), int(three == big));
    }

    // find
    {
        auto show = [&](const char* what, Schema::const_iterator it) {
            std::printf("    find %s: %s\n", what, it == big.end() ? "end" : it->name.c_str());
        };
        const Schema& cb = big;
        show("T7", cb.find("T7"));
        show("T70", cb.find("T70"));
        show("AVeryLongTypeNameOnTheHeap_12", cb.find("AVeryLongTypeNameOnTheHeap_12"));
        show("empty", cb.find(""));
        show("null", cb.find(StringData()));
        show("zzz", cb.find("zzz"));
        show("by object", cb.find(*big.begin()));
        auto mit = big.find("T13");
        std::printf("    mutable find T13: %s\n", mit == big.end() ? "end" : mit->name.c_str());
        schema_vec(big)[3].table_key = TableKey(77);
        schema_vec(big)[9].table_key = TableKey(77);
        auto kit = cb.find(TableKey(77));
        std::printf("    find key 77: %zd\n", kit == big.end() ? -1 : kit - big.begin());
        std::printf("    find key 78: %zd\n", cb.find(TableKey(78)) == big.end() ? -1L : 0L);
        std::printf("    find null key: %d\n", int(big.find(TableKey()) == big.end()));
        Schema empty;
        std::printf("    empty find: %d\n", int(empty.find("x") == empty.end()));
    }

    // operator<<
    {
        Schema p({ObjectSchema("Person", {{"name", PropertyType::String}, {"age", PropertyType::Int | PropertyType::Nullable},
                                          {"dogs", PropertyType::Object | PropertyType::Array, "Dog"},
                                          {"tags", PropertyType::String | PropertyType::Set},
                                          {"map", PropertyType::Mixed | PropertyType::Dictionary | PropertyType::Nullable},
                                          {"owners", PropertyType::LinkingObjects | PropertyType::Array, "Person", "dogs"},
                                          {"d", PropertyType::Decimal}, {"u", PropertyType::UUID}, {"o", PropertyType::ObjectId},
                                          {"f", PropertyType::Float}, {"db", PropertyType::Double}, {"dt", PropertyType::Date},
                                          {"bin", PropertyType::Data}, {"b", PropertyType::Bool}}),
                  ObjectSchema("Dog", {{"name", PropertyType::String}})});
        std::ostringstream ss;
        alloc_begin();
        ss << p;
        alloc_end("print");
        std::string s = ss.str();
        for (auto& ch : s)
            if (ch == '\n')
                ch = '|';
        std::printf("    printed: %s\n", s.c_str());
    }

    // validate
    {
        schema_validate_report("valid", Schema({ObjectSchema("A", {{"x", PropertyType::Int}})}), SchemaValidationMode::Basic);
        Schema dup({ObjectSchema("Dup", {{"x", PropertyType::Int}}), ObjectSchema("Dup", {{"y", PropertyType::Int}}),
                    ObjectSchema("Dup", {{"z", PropertyType::Int}}), ObjectSchema("Other", {{"x", PropertyType::Int}}),
                    ObjectSchema("Other", {{"x", PropertyType::Int}})});
        schema_validate_report("duplicates", dup, SchemaValidationMode::Basic);
        Schema bad({ObjectSchema("A", {{"link", PropertyType::Object | PropertyType::Nullable, "Missing"}})});
        schema_validate_report("missing target", bad, SchemaValidationMode::Basic);

        using OT = ObjectSchema::ObjectType;
        // An embedded cycle E1 -> E2 -> E3 -> E1 (PropertyType == ignores the flags).
        Schema cycle({ObjectSchema("Top", {{"e", PropertyType::Object | PropertyType::Nullable, "E1"}}),
                      ObjectSchema("E1", OT::Embedded, {{"next", PropertyType::Object | PropertyType::Array, "E2"},
                                                         {"to_e2", PropertyType::Object | PropertyType::Nullable, "E2"}}),
                      ObjectSchema("E2", OT::Embedded, {{"to_e3_with_long_property_name", PropertyType::Object | PropertyType::Nullable, "E3"},
                                                         {"top", PropertyType::Object | PropertyType::Nullable, "Top"}}),
                      ObjectSchema("E3", OT::Embedded, {{"back_to_the_first_embedded_type", PropertyType::Object | PropertyType::Nullable, "E1"}})});
        schema_validate_report("cycle", cycle, SchemaValidationMode::Basic);

        // Orphans: more than the 20-element threshold of the string set.
        std::vector<ObjectSchema> orph;
        orph.push_back(ObjectSchema("Root", {{"kept", PropertyType::Object | PropertyType::Nullable, "Kept"}}));
        orph.push_back(ObjectSchema("Kept", OT::Embedded, {{"x", PropertyType::Int}}));
        for (int i = 0; i < 26; ++i)
            orph.push_back(ObjectSchema((i % 2 ? "OrphanWithALongName" : "O") + std::to_string(i), OT::Embedded,
                                        {{"x", PropertyType::Int}}));
        Schema orphans(orph);
        schema_validate_report("orphans basic", orphans, SchemaValidationMode::Basic);
        schema_validate_report("orphans rejected", orphans, SchemaValidationMode::RejectEmbeddedOrphans);
        std::vector<ObjectSchema> few(orph.begin(), orph.begin() + 6);
        schema_validate_report("few orphans rejected", Schema(few), SchemaValidationMode::RejectEmbeddedOrphans);
    }

    // compare
    {
        using OT = ObjectSchema::ObjectType;
        Property pk("id", PropertyType::Int, Property::IsPrimary{true});
        Property idx("indexed", PropertyType::String, Property::IsPrimary{false}, Property::IsIndexed{true});
        Property fts("text", Property::IsFulltextIndexed{true});
        Schema existing({
            ObjectSchema("Same", {{"a", PropertyType::Int}}),
            ObjectSchema("Changed", {pk, {"gone", PropertyType::Int}, {"retype", PropertyType::Int},
                                     {"nullable", PropertyType::Int}, {"required", PropertyType::Int | PropertyType::Nullable},
                                     {"index_me", PropertyType::String}, idx, fts, {"fts_me", PropertyType::String},
                                     {"link", PropertyType::Object | PropertyType::Nullable, "Same"},
                                     {"list", PropertyType::Int | PropertyType::Array}, {"computed", PropertyType::Int}}),
            ObjectSchema("Removed", {{"a", PropertyType::Int}}),
            ObjectSchema("Retyped", OT::TopLevel, {{"a", PropertyType::Int}}),
        });
        ObjectSchema changed("Changed", {{"id", PropertyType::Int}, {"retype", PropertyType::String},
                                         {"nullable", PropertyType::Int | PropertyType::Nullable},
                                         {"required", PropertyType::Int}, Property("index_me", PropertyType::String,
                                         Property::IsPrimary{false}, Property::IsIndexed{true}),
                                         {"indexed", PropertyType::String}, {"text", PropertyType::String},
                                         Property("fts_me", Property::IsFulltextIndexed{true}),
                                         {"link", PropertyType::Object | PropertyType::Nullable, "Other"},
                                         {"list", PropertyType::Int | PropertyType::Set}, {"added", PropertyType::Int},
                                         {"name", PropertyType::String}});
        changed.primary_key = "name";
        changed.computed_properties.push_back(Property("computed", PropertyType::Int));
        Schema target({ObjectSchema("Same", {{"a", PropertyType::Int}}), changed,
                       ObjectSchema("Added", {{"a", PropertyType::Int}, {"b", PropertyType::Int}}),
                       ObjectSchema("Retyped", OT::Embedded, {{"a", PropertyType::Int}}),
                       ObjectSchema("NewOrphan", OT::Embedded, {{"a", PropertyType::Int}})});
        alloc_begin();
        auto c1 = existing.compare(target, SchemaMode::Automatic, false);
        alloc_end("compare");
        schema_print_changes("automatic", c1);
        alloc_begin();
        auto c2 = existing.compare(target, SchemaMode::AdditiveDiscovered, true);
        alloc_end("compare additive discovered");
        schema_print_changes("additive discovered, removals", c2);
        auto c3 = existing.compare(existing, SchemaMode::Automatic, true);
        schema_print_changes("self", c3);
        auto c4 = Schema().compare(big, SchemaMode::AdditiveDiscovered, true);
        schema_print_changes("from empty", c4);
        std::printf("    change ==: %d %d %d\n", int(c1[0] == c1[0]), int(c1.size() > 1 && c1[0] == c1[1]),
                    int(c1 == existing.compare(target, SchemaMode::Automatic, false)));
        int eq = 0;
        for (size_t i = 0; i < c1.size(); ++i)
            for (size_t j = 0; j < c1.size(); ++j)
                eq = eq * 3 + int(c1[i] == c1[j]) + int(i == j);
        std::printf("    change == matrix hash %d\n", eq);
    }

    // copy_keys_from
    {
        Schema mine({ObjectSchema("A", {{"x", PropertyType::Int}, {"y", PropertyType::Int}}),
                     ObjectSchema("C_with_a_long_name_here", {{"x", PropertyType::Int}})});
        schema_vec(mine).reserve(2);
        ObjectSchema a("A", {{"y", PropertyType::Int}, {"extra_property_with_long_name", PropertyType::Int},
                             {"x", PropertyType::Int}, {"z", PropertyType::Int}});
        a.table_key = TableKey(5);
        a.persisted_properties[0].column_key = ColKey(100);
        a.persisted_properties[2].column_key = ColKey(200);
        ObjectSchema b("B_type_name_that_is_long", {{"q", PropertyType::Int}});
        b.table_key = TableKey(6);
        Schema other({a, b, ObjectSchema("Z", {{"k", PropertyType::Int}}), ObjectSchema("0first", {})});
        auto report = [](const char* what, const Schema& s) {
            std::printf("    %s:", what);
            for (auto& o : s) {
                std::printf(" %s[%u]{", o.name.c_str(), o.table_key.value);
                for (auto& p : o.persisted_properties)
                    std::printf("%s:%lld,", p.name.c_str(), (long long)p.column_key.value);
                std::printf("}cap%zu", o.persisted_properties.capacity());
            }
            std::printf(" cap %zu\n", schema_vec(s).capacity());
        };
        Schema m1 = mine;
        alloc_begin();
        m1.copy_keys_from(other, {false, false});
        alloc_end("copy keys");
        report("keys only", m1);
        Schema m2 = mine;
        alloc_begin();
        m2.copy_keys_from(other, {true, false});
        alloc_end("copy keys + types");
        report("types", m2);
        Schema m3 = mine;
        alloc_begin();
        m3.copy_keys_from(other, {false, true});
        alloc_end("copy keys + properties");
        report("properties", m3);
        Schema m4 = mine;
        schema_vec(m4).reserve(20);
        alloc_begin();
        m4.copy_keys_from(other, {true, true});
        alloc_end("copy keys + both");
        report("both", m4);
    }
}

static void object_store_uuid_checks()
{
    std::printf("object_store uuid:\n");
    g_fake_random_device = true;
    alloc_begin();
    std::string first = realm::util::uuid_string();
    alloc_end("uuid first (seeds the engine)");
    std::printf("    device words read: %u\n", g_fake_rd_calls);
    std::printf("    uuid 0: %s (size %zu, capacity %zu)\n", first.c_str(), first.size(), first.capacity());
    alloc_begin();
    std::string second = realm::util::uuid_string();
    alloc_end("uuid second");
    std::printf("    uuid 1: %s\n", second.c_str());
    // 700 more draws: 16 words each, so the engine regenerates its 624-word
    // state (_M_gen_rand) several times.
    uint64_t digest = 1469598103934665603ULL;
    for (int i = 0; i < 700; ++i) {
        std::string s = realm::util::uuid_string();
        for (char ch : s)
            digest = (digest ^ uint8_t(ch)) * 1099511628211ULL;
        if (i % 233 == 0)
            std::printf("    uuid %d: %s\n", i + 2, s.c_str());
    }
    std::printf("    700 uuids digest: %016llx, device words read: %u\n", (unsigned long long)digest,
                g_fake_rd_calls);
    g_fake_random_device = false;
}

static void collection_change_builder_checks()
{
    using namespace realm;
    using _impl::CollectionChangeBuilder;
    std::printf("collection_change_builder:\n");
    uint64_t seed = 12345;
    auto rnd = [&](uint64_t n) {
        seed = seed * 6364136223846793005ULL + 1442695040888963407ULL;
        return (seed >> 33) % n;
    };

    // calculate(): sorted diff with duplicate keys, moves and modifications
    auto calc = [&](const char* what, std::vector<int64_t> a, std::vector<int64_t> b, bool in_order) {
        ObjKeys prev(a), next(b);
        auto changed = [](ObjKey k) {
            return k.value % 3 == 0;
        };
        alloc_begin();
        auto c = CollectionChangeBuilder::calculate(prev, next, changed, in_order);
        alloc_end(what);
        ccb_print(what, c);
    };
    calc("calc empty", {}, {}, false);
    calc("calc same", {1, 2, 3}, {1, 2, 3}, false);
    calc("calc ins/del", {1, 2, 3, 4}, {0, 2, 4, 5}, false);
    calc("calc swap", {1, 2, 3, 4, 5}, {5, 2, 3, 4, 1}, false);
    calc("calc in order", {1, 2, 3, 4, 5}, {5, 2, 3, 4, 1}, true);
    calc("calc dupes", {7, 3, 7, 3, 9, 7}, {3, 7, 7, 9, 3, 7, 1}, false);
    std::vector<int64_t> big_a, big_b;
    for (int i = 0; i < 60; ++i)
        big_a.push_back(int64_t(rnd(25)));
    big_b = big_a;
    for (int i = 0; i < 40; ++i)
        std::swap(big_b[rnd(60)], big_b[rnd(60)]);
    big_b.erase(big_b.begin() + 10, big_b.begin() + 14);
    for (int i = 0; i < 6; ++i)
        big_b.insert(big_b.begin() + rnd(big_b.size()), int64_t(rnd(40)));
    calc("calc big", big_a, big_b, false);
    // A callback that throws out of calculate(): the partly built result and
    // both row-info vectors must be freed on the way out.
    for (bool in_order : {false, true}) {
        ObjKeys prev(std::vector<int64_t>{1, 2, 3, 4, 5, 6}), next(std::vector<int64_t>{6, 2, 3, 4, 5, 1, 7});
        int calls = 0;
        auto changed = [&](ObjKey k) -> bool {
            if (++calls == 3)
                throw std::runtime_error("did_change threw at " + std::to_string(k.value));
            return false;
        };
        alloc_begin();
        try {
            auto c = CollectionChangeBuilder::calculate(prev, next, changed, in_order);
            std::printf("    calc throw: no throw\n");
        }
        catch (const std::runtime_error& e) {
            std::printf("    calc throw: caught \"%s\" after %d calls\n", e.what(), calls);
        }
        alloc_end(in_order ? "calc throw in order" : "calc throw");
    }
    {
        std::vector<size_t> a{4, 1, 4, 2, 8}, b{1, 4, 8, 4, 2, 3};
        auto changed = [](size_t n) {
            return n == 4;
        };
        alloc_begin();
        auto c = CollectionChangeBuilder::calculate(a, b, changed);
        alloc_end("calc rows");
        ccb_print("calc rows", c);
    }

    // Generic operations with column tracking
    CollectionChangeBuilder b1;
    alloc_begin();
    b1.insert(0, 3);
    b1.modify(1, 5);
    b1.modify(2, 7);
    b1.modify(4);
    b1.erase(0);
    b1.move(1, 0);
    b1.insert(5, 2, false);
    b1.modify(0, 5);
    alloc_end("ops");
    ccb_print("ops", b1);

    // LinkList semantics: moves of pre-existing rows
    CollectionChangeBuilder b2;
    alloc_begin();
    b2.move(2, 6);
    b2.move(6, 1);
    b2.move(4, 0);
    b2.modify(3, 9);
    b2.erase(5);
    b2.move(0, 4);
    b2.clean_up_stale_moves();
    alloc_end("moves");
    ccb_print("moves", b2);

    // merge(): both sides with moves and columns
    CollectionChangeBuilder b3({1, 4}, {0, 6}, {2, 3}, {{5, 2}}, false, false);
    ccb_print("ctor", b3);
    b3.modify(2, 5);
    b3.modify(7, 11);
    CollectionChangeBuilder b4;
    b4.move(2, 0);
    b4.move(7, 3);
    b4.erase(1);
    b4.insert(4);
    b4.modify(3, 11);
    b4.modify(5, 13);
    alloc_begin();
    b3.merge(std::move(b4));
    alloc_end("merge");
    ccb_print("merge", b3);
    ccb_print("merged-from", b4);
    alloc_begin();
    b3.merge(std::move(b1));
    alloc_end("merge 2");
    ccb_print("merge 2", b3);
    CollectionChangeBuilder b5;
    alloc_begin();
    b5.merge(std::move(b3));
    alloc_end("merge into empty");
    ccb_print("merge into empty", b5);

    alloc_begin();
    auto fin = std::move(b5).finalize();
    alloc_end("finalize");
    ccb_print("finalize", fin);

    // A merge whose other side tracks no columns: its `columns[col]` entries
    // are created first, which allocates its buckets before this side's
    // nodes.
    {
        CollectionChangeBuilder x;
        x.modify(1, 21);
        x.modify(2, 22);
        x.insert(0);
        CollectionChangeBuilder y;
        y.insert(3);
        y.erase(0);
        alloc_begin();
        x.merge(std::move(y));
        alloc_end("merge no columns");
        ccb_print("merge no columns", x);
    }
    // Appending one move to four (capacity 4): the vector grows to twice.
    {
        CollectionChangeBuilder x;
        x.move(9, 0);
        x.move(9, 1);
        x.move(9, 2);
        x.move(9, 3);
        CollectionChangeBuilder y;
        y.move(20, 5);
        alloc_begin();
        x.merge(std::move(y));
        alloc_end("merge append move");
        ccb_print("merge append move", x);
    }
    // Many random diffs: a digest of every result and allocation size.
    {
        uint64_t digest = 1469598103934665603ULL;
        auto mix = [&](uint64_t v) {
            digest = (digest ^ v) * 1099511628211ULL;
        };
        for (int round = 0; round < 300; ++round) {
            size_t n = 1 + rnd(40);
            std::vector<int64_t> a, b;
            for (size_t i = 0; i < n; ++i)
                a.push_back(int64_t(rnd(round % 2 ? 1000 : n)));
            b = a;
            size_t swaps = rnd(6);
            for (size_t i = 0; i < swaps; ++i)
                std::swap(b[rnd(b.size())], b[rnd(b.size())]);
            if (rnd(3) == 0 && b.size() > 2)
                b.erase(b.begin() + rnd(b.size()));
            if (rnd(3) == 0)
                b.insert(b.begin() + rnd(b.size() + 1), int64_t(rnd(1000)));
            if (rnd(4) == 0 && b.size() > 3)
                std::rotate(b.begin(), b.begin() + rnd(b.size()), b.end());
            ObjKeys prev(a), next(b);
            auto changed = [&](ObjKey k) {
                return (k.value + round) % 5 == 0;
            };
            alloc_begin();
            auto c = CollectionChangeBuilder::calculate(prev, next, changed, false);
            g_alloc_log = false;
            for (size_t i = 0; i < g_alloc_len; ++i)
                mix(uint8_t(g_alloc_buf[i]));
            for (auto* set : {&c.deletions, &c.insertions, &c.modifications}) {
                for (auto r : *set) {
                    mix(r.first);
                    mix(r.second);
                }
                mix(0xfffe);
            }
            mix(0xffff);
        }
        std::printf("    random diffs digest: %016llx\n", (unsigned long long)digest);
    }

    alloc_begin();
    b2.clear(10);
    alloc_end("clear");
    ccb_print("clear", b2);
    alloc_begin();
    {
        CollectionChangeBuilder tmp = std::move(b2);
    }
    alloc_end("dtor");
}

static void notification_token_checks()
{
    using namespace realm;
    std::printf("notification_token:\n");
    check(sizeof(NotificationToken) == 24, "sizeof(NotificationToken)");
    char tmpl[] = "/tmp/rntXXXXXX";
    std::string dir = mkdtemp(tmpl);
    RealmConfig cfg;
    cfg.path = dir + "/nt.realm";
    cfg.schema = Schema{{"T", {{"v", PropertyType::Int}}}};
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    {
        auto realm = Realm::get_shared_realm(cfg);
        Results r(realm, realm->read_group().get_table("class_T"));
        int calls = 0;
        auto cb = [&](CollectionChangeSet) {
            ++calls;
        };
        alloc_begin();
        {
            NotificationToken t1 = r.add_notification_callback(cb);
            nt_report("t1", t1);
            NotificationToken t2(std::move(t1));
            nt_report("moved-from t1", t1);
            nt_report("t2", t2);
            NotificationToken t3 = r.add_notification_callback(cb);
            nt_report("t3", t3);
            t3 = std::move(t2);
            nt_report("t3 = move(t2)", t3);
            nt_report("moved-from t2", t2);
            auto* volatile self = &t3;
            t3 = std::move(*self);
            nt_report("t3 = move(t3)", t3);
            try {
                t3.suppress_next();
                std::printf("    suppress_next outside a write: no throw\n");
            }
            catch (const std::exception& e) {
                std::printf("    suppress_next outside a write: %s\n", e.what());
            }
            nt_report("after throwing suppress_next", t3);
            realm->begin_transaction();
            t3.suppress_next();
            realm->cancel_transaction();
            nt_report("after suppress_next in a write", t3);
            NotificationToken empty;
            empty.unregister();
            nt_report("empty after unregister", empty, false);
            NotificationToken t4 = r.add_notification_callback(cb);
            t4 = std::move(empty);
            nt_report("t4 = move(empty)", t4, false);
            t3.unregister();
            nt_report("t3 after unregister", t3);
            t3.unregister();
            NotificationToken t5 = r.add_notification_callback(cb);
            nt_report("t5 (destroyed registered)", t5);
        }
        alloc_end("token ops");
        std::printf("    callbacks run: %d\n", calls);
        realm->close();
    }
    Realm::delete_files(cfg.path);
    rmdir(dir.c_str());
}

static void bson_checks()
{
    using namespace realm;
    using bson::Bson;
    std::printf("bson:\n");
    const char* inputs[] = {
        "null",
        "true",
        " false ",
        "42",
        "-7",
        "9223372036854775807",
        "9223372036854775808",
        "18446744073709551615",
        "3.25",
        "-0.0",
        "1e400",
        "\"short\"",
        "\"a string that is longer than fifteen chars\"",
        "\"esc \\\" \\\\ \\/ \\b \\f \\n \\r \\t \\u0001 \\u00e9 \\ud83d\\ude00\"",
        "[]",
        "[1,2,3,4,5,6,7,8,9]",
        "[[1,[2,[3,\"deep string longer than 15\"]]],{},[]]",
        "{}",
        "{\"a\":1}",
        "{\"a\":1,\"b\":\"two\",\"c\":[1,{\"d\":null}],\"e\":{\"f\":{\"g\":\"a string longer than 15\"},\"h\":[true]},"
        "\"k5\":5,\"k6\":6.5,\"k7\":\"seven\",\"k8\":[],\"k9\":{},\"a key that is longer than 15\":-1,\"k11\":11,"
        "\"k12\":12,\"k13\":13,\"k14\":14,\"k15\":15,\"k16\":16,\"k17\":17}",
        "{\"key number 0\":0,\"key number 1\":1,\"key number 2\":2,\"key number 3\":3,\"key number 4\":4,\"key number 5\":5,\"key number 6\":6,\"key number 7\":7,\"key number 8\":8,\"key number 9\":9,\"key number 10\":10,\"key number 11\":11,\"key number 12\":12,\"key number 13\":13,\"key number 14\":14,\"key number 15\":15,\"key number 16\":16,\"key number 17\":17,\"key number 18\":18,\"key number 19\":19,\"key number 20\":20,\"key number 21\":21,\"key number 22\":22,\"key number 23\":23,\"key number 24\":24,\"key number 25\":25,\"key number 26\":26,\"key number 27\":27,\"key number 28\":28,\"key number 29\":29,\"key number 3\":\"dup past the small-size threshold\",\"key number 25\":[25]}",
        "{\"a\":1,\"a\":\"dup value longer than 15 chars\"}",
        "{\"\":1}",
        "{\"$unknown\":1}",
        "{\"$numberInt\":\"42\"}",
        "{\"$numberInt\":\"-2147483648\"}",
        "{\"$numberInt\":\"2147483648\"}",
        "{\"$numberInt\":\"99999999999999999999\"}",
        "{\"$numberInt\":\"abc\"}",
        "{\"$numberInt\":\"  12xyz\"}",
        "{\"$numberInt\":5}",
        "{\"$numberInt\":\"1\",\"extra\":2}",
        "{\"$numberLong\":\"-123456789012\"}",
        "{\"$numberLong\":\"99999999999999999999\"}",
        "{\"$numberLong\":\"\"}",
        "{\"$numberDouble\":\"1.5\"}",
        "{\"$numberDouble\":\"1e999\"}",
        "{\"$numberDouble\":\"-Infinity\"}",
        "{\"$numberDouble\":\"NaN\"}",
        "{\"$numberDouble\":\"x\"}",
        "{\"$numberDouble\":null}",
        "{\"$numberDecimal\":\"123.456E7\"}",
        "{\"$numberDecimal\":\"-Infinity\"}",
        "{\"$numberDecimal\":\"NaN\"}",
        "{\"$numberDecimal\":\"1234567890123456789012345678901234\"}",
        "{\"$numberDecimal\":[]}",
        "{\"$oid\":\"0123456789abcdef01234567\"}",
        "{\"$oid\":{}}",
        "{\"$uuid\":\"01234567-89ab-cdef-0123-456789abcdef\"}",
        "{\"$uuid\":\"not a uuid string\"}",
        "{\"$uuid\":false}",
        "{\"$date\":{\"$numberLong\":\"1700000000123\"}}",
        "{\"$date\":-1500}",
        "{\"$date\":12345}",
        "{\"$maxKey\":1}",
        "{\"$minKey\":1}",
        "{\"$maxKey\":1,\"x\":2}",
        "{\"$binary\":{\"base64\":\"AAECAwQ=\",\"subType\":\"00\"}}",
        "{\"$binary\":{\"subType\":\"05\",\"base64\":\"AAECAwQFBgcICQoLDA0ODxAREhMUFRYX\"}}",
        "{\"$binary\":{\"base64\":\"ASNFZ4mrze8BI0VniavN7w==\",\"subType\":\"04\"}}",
        "{\"$binary\":{\"base64\":\"\",\"subType\":\"0\"}}",
        "{\"$binary\":{\"base64\":\"!!!!\",\"subType\":\"00\"}}",
        "{\"$binary\":{\"base64\":\"AA==\",\"subType\":\"zz\"}}",
        "{\"$binary\":{\"base64\":\"AA==\",\"subType\":\"fffffffffffffffffffff\"}}",
        "{\"$binary\":{\"base64\":\"AA==\"}}",
        "{\"$binary\":{\"base64\":5,\"subType\":\"00\"}}",
        "{\"$binary\":{\"subType\":\"00\",\"x\":\"1\"}}",
        "{\"$binary\":{\"base64\":\"AAAA\",\"base64\":\"AAECAwQFBgcICQoLDA0ODxAREhM=\"}}",
        "{\"$binary\":[1,2]}",
        "{\"$binary\":\"AA==\",\"$type\":\"00\"}",
        "{\"$regularExpression\":{\"pattern\":\"^a.*b$ with a long pattern\",\"options\":\"im\"}}",
        "{\"$regularExpression\":{\"options\":\"xs\",\"pattern\":\"p\"}}",
        "{\"$regularExpression\":{\"pattern\":\"p\",\"options\":\"q\"}}",
        "{\"$regularExpression\":{\"pattern\":\"short\",\"pattern\":\"a much longer pattern string\"}}",
        "{\"$regularExpression\":{\"pattern\":\"p\"}}",
        "{\"$regularExpression\":{\"pattern\":1,\"options\":\"\"}}",
        "{\"$timestamp\":{\"t\":123,\"i\":4}}",
        "{\"$timestamp\":{\"i\":4,\"t\":1.9}}",
        "{\"$timestamp\":{\"t\":-1,\"i\":5000000000}}",
        "{\"$timestamp\":{\"t\":true,\"i\":-2.5}}",
        "{\"$timestamp\":{\"t\":\"x\",\"i\":1}}",
        "{\"$timestamp\":{\"t\":1}}",
        "{\"$timestamp\":{\"t\":1,\"x\":2}}",
        "{\"doc\":{\"$numberLong\":\"7\"},\"arr\":[{\"$oid\":\"0123456789abcdef01234567\"},{\"$minKey\":1}],"
        "\"bad\":{\"$numberInt\":\"oops\"}}",
        "",
        "   ",
        "tru",
        "nul",
        "{\"a\":}",
        "[1,2",
        "{\"a\" 1}",
        "{\"a\":1,}",
        "{1:2}",
        "1 2",
        "\"unterminated",
        "\"\\uD800\"",
        "\"\\x\"",
        "\"bad utf8 \xff\"",
        "\"ctl \x01\"",
        "-",
        "01",
        "[1,2,{\"b\":\"a long string value here!!\",\"c\":[1,2,3]},{\"d\":",
    };
    for (const char* in : inputs) {
        std::printf("  input [%s]\n", in);
        util::Span<const char> sp(in, std::strlen(in));
        alloc_begin();
        bool ok = bson::accept(sp);
        alloc_end("accept");
        std::printf("    accept: %d\n", int(ok));
        alloc_begin();
        try {
            Bson b = bson::parse(sp);
            alloc_end("parse");
            std::printf("    type %d\n", int(b.type()));
            bson_value_ops(b);
            alloc_begin();
        }
        catch (const std::exception& e) {
            bson_report("parse", e);
            alloc_begin();
        }
        alloc_end("tail");
    }

    // Documents compare as maps (key order ignored); arrays in order.
    auto P = [](const char* s) {
        return bson::parse(util::Span<const char>(s, std::strlen(s)));
    };
    struct Pair {
        const char* a;
        const char* b;
    } pairs[] = {
        {"{\"x\":1,\"y\":[1,2]}", "{\"y\":[1,2],\"x\":1}"},
        {"{\"x\":1,\"y\":[1,2]}", "{\"y\":[2,1],\"x\":1}"},
        {"{\"x\":1}", "{\"x\":1,\"z\":2}"},
        {"[1,2,3]", "[1,2,3]"},
        {"[1,2,3]", "[1,2]"},
        {"{\"$regularExpression\":{\"pattern\":\"p\",\"options\":\"im\"}}",
         "{\"$regularExpression\":{\"pattern\":\"p\",\"options\":\"mi\"}}"},
        {"{\"$regularExpression\":{\"pattern\":\"a long regex pattern text\",\"options\":\"\"}}",
         "{\"$regularExpression\":{\"pattern\":\"a long regex pattern texT\",\"options\":\"\"}}"},
        {"{\"$timestamp\":{\"t\":1,\"i\":2}}", "{\"$timestamp\":{\"t\":1,\"i\":3}}"},
        {"{\"$date\":5}", "{\"$date\":5}"},
        {"1", "{\"$numberInt\":\"1\"}"},
        {"1.5", "1.5"},
        {"\"s\"", "\"s\""},
        {"null", "null"},
        {"{\"$maxKey\":1}", "{\"$maxKey\":1}"},
        {"{\"$binary\":{\"base64\":\"AAEC\",\"subType\":\"00\"}}", "{\"$binary\":{\"base64\":\"AAED\",\"subType\":\"00\"}}"},
        {"{\"$uuid\":\"01234567-89ab-cdef-0123-456789abcdef\"}", "{\"$uuid\":\"01234567-89ab-cdef-0123-456789abcdef\"}"},
        {"{\"$oid\":\"0123456789abcdef01234567\"}", "{\"$oid\":\"0123456789abcdef01234568\"}"},
        {"{\"$numberDecimal\":\"1.0\"}", "{\"$numberDecimal\":\"1.00\"}"},
    };
    for (auto& pr : pairs) {
        Bson a = P(pr.a);
        Bson b = P(pr.b);
        alloc_begin();
        bool eq = a == b;
        bool ne = a != b;
        alloc_end("eq");
        std::printf("  [%s] == [%s]: %d %d\n", pr.a, pr.b, int(eq), int(ne));
    }

    // Values the parser cannot produce: invalid UTF-8 in strings and keys,
    // non-finite doubles, raw binary.
    {
        std::vector<Bson> vals;
        vals.emplace_back(std::string("bad \xff utf8 in a long string"));
        vals.emplace_back(std::string("trunc \xc3"));
        vals.emplace_back(std::string("ok \xc3\xa9 \xf0\x9f\x98\x80"));
        vals.emplace_back(std::numeric_limits<double>::infinity());
        vals.emplace_back(-std::numeric_limits<double>::infinity());
        vals.emplace_back(std::numeric_limits<double>::quiet_NaN());
        vals.emplace_back(0.1);
        vals.emplace_back(1e300);
        vals.emplace_back(std::vector<char>{'\0', '\x01', '\xff', 'a'});
        vals.emplace_back(Timestamp(-5, -300000000));
        vals.emplace_back(Decimal128("-0.000123"));
        vals.emplace_back(bson::RegularExpression("p\"q", "imsx"));
        bson::BsonDocument d;
        d["k\xff"] = Bson(1);
        vals.emplace_back(d);
        bson::BsonDocument d2;
        d2["\"quoted\" key that is long"] = Bson("v");
        d2["second"] = Bson(true);
        vals.emplace_back(std::move(d2));
        bson::BsonArray arr{Bson(1), Bson("two"), Bson()};
        vals.emplace_back(arr);
        for (auto& v : vals) {
            std::printf("  value type %d\n", int(v.type()));
            bson_value_ops(v);
        }
    }
}

static void to_json_checks()
{
    using namespace realm;
    std::printf("to_json:\n");
    Group g;
    auto E = g.add_table("class_E", Table::Type::Embedded);
    auto ce_v = E->add_column(type_Int, "v");
    auto B = g.add_table_with_primary_key("class_B", type_Int, "id");
    auto cb_n = B->add_column(type_String, "n", true);
    auto C = g.add_table_with_primary_key("class_C", type_String, "name");
    auto D = g.add_table("class_D");
    auto cd_x = D->add_column(type_Int, "x");
    auto A = g.add_table("class_A");
    auto ca_i = A->add_column(type_Int, "i");
    auto ca_ni = A->add_column(type_Int, "ni", true);
    auto ca_b = A->add_column(type_Bool, "b", true);
    auto ca_s = A->add_column(type_String, "s", true);
    auto ca_d = A->add_column(type_Double, "d", true);
    auto ca_f = A->add_column(type_Float, "f", true);
    auto ca_ts = A->add_column(type_Timestamp, "ts", true);
    auto ca_dec = A->add_column(type_Decimal, "dec", true);
    auto ca_oid = A->add_column(type_ObjectId, "oid", true);
    auto ca_uu = A->add_column(type_UUID, "uu", true);
    auto ca_bin = A->add_column(type_Binary, "bin", true);
    auto ca_m = A->add_column(type_Mixed, "m", true);
    auto ca_m2 = A->add_column(type_Mixed, "m2", true);
    auto ca_lb = A->add_column(*B, "lb");
    auto ca_ld = A->add_column(*D, "ld");
    auto ca_le = A->add_column(*E, "le");
    auto ca_llb = A->add_column_list(*B, "llb");
    auto ca_lld = A->add_column_list(*D, "lld");
    auto ca_li = A->add_column_list(type_Int, "li");
    auto ca_ls = A->add_column_list(type_String, "ls", true);
    auto ca_lm = A->add_column_list(type_Mixed, "lm", true);
    auto ca_si = A->add_column_set(type_Int, "si");
    auto ca_sb = A->add_column_set(*B, "sb");
    auto ca_dm = A->add_column_dictionary(type_Mixed, "dm", true);
    auto ca_db = A->add_column_dictionary(*B, "db");
    auto ca_lle = A->add_column_list(*E, "lle");
    for (int64_t k = 1; k <= 3; ++k)
        B->create_object_with_primary_key(k).set(cb_n, k == 2 ? StringData() : StringData("b\"\n\t\\" + std::to_string(k)));
    auto c1 = C->create_object_with_primary_key("c\x01one");
    auto c2 = C->create_object_with_primary_key("c2");
    for (int64_t k = 0; k < 3; ++k)
        D->create_object().set(cd_x, k * 10);
    auto bk = [&](int64_t pk) { return B->get_objkey_from_primary_key(pk); };

    auto a0 = A->create_object();
    auto a1 = A->create_object();
    a1.set(ca_i, int64_t(-42));
    a1.set(ca_ni, int64_t(7));
    a1.set(ca_b, true);
    a1.set(ca_s, StringData("quote\" back\\ nl\n cr\r tab\t ff\f bs\b ctl\x01 end and a longer tail"));
    a1.set(ca_d, 3.141592653589793);
    a1.set(ca_f, 2.5f);
    a1.set(ca_ts, Timestamp(1700000000, 123456789));
    a1.set(ca_dec, Decimal128("123.456E7"));
    a1.set(ca_oid, ObjectId("0123456789abcdef01234567"));
    a1.set(ca_uu, UUID("01234567-89ab-cdef-0123-456789abcdef"));
    a1.set(ca_bin, BinaryData("binary\0data with a nul", 22));
    a1.set(ca_m, Mixed(ObjLink(B->get_key(), bk(2))));
    a1.set(ca_m2, Mixed(ObjLink(C->get_key(), c1.get_key())));
    a1.set(ca_lb, bk(3));
    a1.set(ca_ld, D->get_object(1).get_key());
    a1.create_and_set_linked_object(ca_le).set(ce_v, int64_t(99));
    {
        auto l = a1.get_linklist(ca_llb);
        l.add(bk(1));
        l.add(bk(3));
        auto l2 = a1.get_linklist(ca_lld);
        l2.add(D->get_object(2).get_key());
        auto li = a1.get_list<Int>(ca_li);
        for (int i = 0; i < 5; ++i)
            li.add(i * i - 3);
        auto ls = a1.get_list<String>(ca_ls);
        ls.add("x");
        ls.add(StringData());
        ls.add("y\"z");
        auto lm = a1.get_list<Mixed>(ca_lm);
        lm.add(Mixed(int64_t(1)));
        lm.add(Mixed("str"));
        lm.add(Mixed());
        lm.add(Mixed(1.5));
        lm.add(Mixed(Timestamp(5, 6)));
        lm.add(Mixed(ObjLink(D->get_key(), D->get_object(0).get_key())));
        lm.add(Mixed(BinaryData("ab", 2)));
        lm.add(Mixed(UUID("01234567-89ab-cdef-0123-456789abcdef")));
        auto si = a1.get_set<Int>(ca_si);
        si.insert(5);
        si.insert(-1);
        auto sb = a1.get_linkset(ca_sb);
        sb.insert(bk(2));
        auto dm = a1.get_dictionary(ca_dm);
        dm.insert("k1", 1);
        dm.insert("k\"2", "v");
        dm.insert("k3", Mixed(ObjLink(B->get_key(), bk(1))));
        dm.insert("k4", Mixed());
        auto db = a1.get_dictionary(ca_db);
        db.insert("one", bk(1));
        auto lle = a1.get_linklist(ca_lle);
        lle.create_and_insert_linked_object(0).set(ce_v, int64_t(5));
        lle.create_and_insert_linked_object(1).set(ce_v, int64_t(6));
    }
    // a2: nested Mixed collections in m and the mixed list
    auto a2 = A->create_object();
    a2.set_collection(ca_m, CollectionType::Dictionary);
    {
        auto top = a2.get_dictionary_ptr(ca_m);
        top->insert("a", 1);
        top->insert_collection("l", CollectionType::List);
        auto l = top->get_list("l");
        l->add(Mixed("deep"));
        l->insert_collection(1, CollectionType::Dictionary);
        l->get_dictionary(1)->insert("z", 2.0);
    }
    a2.set_collection(ca_m2, CollectionType::List);
    a2.get_list_ptr<Mixed>(ca_m2)->add(Mixed(int64_t(3)));

    tj_write("A a0", [&](std::ostream& os, JSONOutputMode m) { a0.to_json(os, m); });
    tj_write("A a1", [&](std::ostream& os, JSONOutputMode m) { a1.to_json(os, m); });
    tj_write("A a2", [&](std::ostream& os, JSONOutputMode m) { a2.to_json(os, m); });
    tj_write("B table", [&](std::ostream& os, JSONOutputMode m) { B->to_json(os, m); });
    tj_write("C table", [&](std::ostream& os, JSONOutputMode m) { C->to_json(os, m); });
    tj_write("D table", [&](std::ostream& os, JSONOutputMode m) { D->to_json(os, m); });
    tj_write("group", [&](std::ostream& os, JSONOutputMode m) { g.to_json(os, m); });
    tj_write("schema", [&](std::ostream& os, JSONOutputMode) { g.schema_to_json(os); });
    {
        Mixed vals[] = {Mixed(),
                        Mixed(int64_t(-5)),
                        Mixed(true),
                        Mixed(false),
                        Mixed(1.0f / 3),
                        Mixed(1.0 / 3),
                        Mixed(-0.0),
                        Mixed(1e300),
                        Mixed("plain"),
                        Mixed(StringData("esc\"\\\n", 6)),
                        Mixed(BinaryData("\xff\x00\x10", 3)),
                        Mixed(Timestamp(-1, -5)),
                        Mixed(Timestamp(0, 0)),
                        Mixed(Decimal128("-1.5")),
                        Mixed(Decimal128(realm::null())),
                        Mixed(ObjectId("ffffffffffffffffffffffff")),
                        Mixed(UUID()),
                        Mixed(ObjKey(17)),
                        Mixed(ObjLink(TableKey(3), ObjKey(4)))};
        int n = 0;
        for (auto& v : vals) {
            std::string label = "mixed " + std::to_string(n++);
            tj_write(label.c_str(), [&](std::ostream& os, JSONOutputMode m) { v.to_json(os, m); });
            std::ostringstream x, xp;
            alloc_begin();
            v.to_xjson(x);
            v.to_xjson_plus(xp);
            alloc_end(label.c_str());
            tj_out("xjson", x.str());
            tj_out("xjson+", xp.str());
        }
    }

    // set_json
    const char* docs[] = {
        "null", "true", "false", "0", "-0", "42", "-42", "18446744073709551615", "18446744073709551616",
        "-9223372036854775808", "-9223372036854775809", "1.5", "-1.5e10", "1E-3", "1e999", "-1e999", "1.000000000000000000000000e999", "[1, -2.50000000000000000000e+99999]", "0.0",
        "\"\"", "\"short\"", "\"exactly fifteen\"", "\"sixteen chars!!!\"", "\"a string of twenty nine bytes\"",
        "\"a considerably longer string of more than thirty bytes\"", "\"esc \\\" \\\\ \\/ \\b \\f \\n \\r \\t\"",
        "\"\\u0041\\u00e9\\u20ac\\ud83d\\ude00\"", "\"\xc3\xa9\xe2\x82\xac\xf0\x9f\x98\x80\"", "  \t\r\n 7 \n",
        "\xef\xbb\xbf" "5", "[]", "{}", "[1,2,3]", "[null,true,\"x\",1.5,-3,[],{}]",
        "{\"a\":1,\"b\":\"two\",\"c\":[1,{\"d\":null}],\"e\":{\"f\":{\"g\":[[],[[]]]}}}",
        "{\"z\":1,\"a\":2,\"m\":3,\"b\":4,\"y\":5,\"c\":6,\"x\":7,\"d\":8,\"w\":9,\"e\":10}",
        "{\"dup\":1,\"dup\":{\"x\":[1,2]},\"dup\":\"last\"}",
        "{\"a key longer than fifteen bytes\":\"and a value longer than fifteen\",\"k\":[\"list item longer than "
        "fifteen\"]}",
        "[[[[[[[[[[1]]]]]]]]]]", "[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20]",
        // errors
        "", "   ", "nul", "tru", "fals", "[", "]", "{", "}", "[1,]", "[1 2]", "{\"a\"}", "{\"a\":}", "{\"a\":1,}",
        "{1:2}", "{\"a\":1 \"b\":2}", "1 2", "\"unterminated", "\"bad \\x escape\"", "\"\\u12\"", "\"\\ud800\"",
        "\"\\ud800\\u0041\"", "\"\\udc00\"", "\"ctl \x01 char\"", "\"nl \n char\"", "\"\x80\"", "\"\xc3\x28\"",
        "\"\xe0\x80\x80\"", "\"\xed\xa0\x80\"", "\"\xf0\x80\x80\x80\"", "\"\xf4\x90\x80\x80\"", "\"\xf5\"",
        "-", "-a", "01", "1.", "1.e5", "1e", "1e+", "+1", ".5", "\xef\xbb", "\xef\xbb\xbe", "@",
        "[1,2,3,4,5,6,7,8,9,0,1,2,3,4,5,6,7,8,9,0 x]", "{\"a\":[1,{\"b\":[true,false,null,\"s\"]}],\"c\":@}",
        "\"a long string before an error ..........\" x",
    };
    auto obj = A->create_object();
    int n = 0;
    for (auto d : docs) {
        std::printf("  set_json %d \"%s\"\n", n++, d);
        alloc_begin();
        try {
            obj.set_json(ca_m, d);
            g_alloc_log = false;
            std::ostringstream os;
            obj.to_json(os, output_mode_json);
            std::printf("    ok %s\n", os.str().c_str());
        }
        catch (const Exception& e) {
            g_alloc_log = false;
            std::printf("    threw %s code %d \"%s\"\n", typeid(e).name(), int(e.code()), e.what());
        }
        std::printf("    allocs: %s\n", g_alloc_buf);
    }
    // embedded NUL inside the view, and a non-Mixed column
    {
        alloc_begin();
        try {
            obj.set_json(ca_m, StringData("[1]\0garbage", 11));
            g_alloc_log = false;
            std::printf("  set_json nul: ok %s\n", obj.get_any(ca_m).is_type(type_List) ? "list" : "?");
        }
        catch (const Exception& e) {
            g_alloc_log = false;
            std::printf("  set_json nul: threw %d \"%s\"\n", int(e.code()), e.what());
        }
        std::printf("    allocs: %s\n", g_alloc_buf);
        alloc_begin();
        try {
            obj.set_json(ca_i, "[1]");
            g_alloc_log = false;
            std::printf("  set_json on int: ok\n");
        }
        catch (const Exception& e) {
            g_alloc_log = false;
            std::printf("  set_json on int: threw %d \"%s\"\n", int(e.code()), e.what());
        }
        std::printf("    allocs: %s\n", g_alloc_buf);
    }
    std::fflush(stdout);
}

// --- table.cpp ---
// The Table members the traces never reach: schema JSON, every find_first<T>
// (leaf scan, search-index and primary-key paths), counts, find_all and
// sorted views, where(Dictionary), enumerated strings, global keys and
// tombstones, bulk creation, recursive removal, nullability changes,
// aggregates, primary-key changes and a free-standing Table. Each step's
// result and exact allocation sequence (fnv) are printed.

static void tbl_child()
{
    using namespace realm;
    mallopt(M_PERTURB, 0x5a);
    g_gr_dir = "/nonexistent";
    const std::string path = "/tmp/unwind_tbl_probe.realm";
    DB::delete_files(path, nullptr, true);
    auto db = DB::create(make_in_realm_history(), path);
    auto tr = db->start_write();
    TableRef p, t, e, g;
    std::map<std::string, ColKey> c;
    gr_try("schema", [&] {
        p = tr->add_table_with_primary_key("class_P", type_Int, "id");
        c["pname"] = p->add_column(type_String, "name", true);
        e = tr->add_table("class_E", Table::Type::Embedded);
        c["ex"] = e->add_column(type_Int, "x");
        t = tr->add_table("class_T");
        c["i"] = t->add_column(type_Int, "i");
        c["i?"] = t->add_column(type_Int, "i?", true);
        c["b"] = t->add_column(type_Bool, "b");
        c["b?"] = t->add_column(type_Bool, "b?", true);
        c["f?"] = t->add_column(type_Float, "f?", true);
        c["d?"] = t->add_column(type_Double, "d?", true);
        c["s"] = t->add_column(type_String, "s");
        c["s?"] = t->add_column(type_String, "s?", true);
        c["bin?"] = t->add_column(type_Binary, "bin?", true);
        c["ts?"] = t->add_column(type_Timestamp, "ts?", true);
        c["dec?"] = t->add_column(type_Decimal, "dec?", true);
        c["oid"] = t->add_column(type_ObjectId, "oid");
        c["oid?"] = t->add_column(type_ObjectId, "oid?", true);
        c["uuid"] = t->add_column(type_UUID, "uuid");
        c["uuid?"] = t->add_column(type_UUID, "uuid?", true);
        c["m?"] = t->add_column(type_Mixed, "m?", true);
        c["link"] = t->add_column(*p, "link");
        c["emb"] = t->add_column(*e, "emb");
        c["ls"] = t->add_column_list(type_String, "ls");
        c["li"] = t->add_column_list(type_Int, "li");
        c["li?"] = t->add_column_list(type_Int, "li?", true);
        c["sm"] = t->add_column_set(type_Mixed, "sm");
        c["dm"] = t->add_column_dictionary(type_Mixed, "dm");
        c["ft"] = t->add_column(type_String, "ft");
        g = tr->add_table("class_G");
        c["gx"] = g->add_column(type_Int, "gx");
    });
    const char* words[] = {"alpha", "beta", "gamma beta", "delta", "alpha omega"};
    std::vector<ObjKey> keys;
    gr_try("fill", [&] {
        for (int i = 0; i < 6; ++i)
            p->create_object_with_primary_key(int64_t(i * 10)).set(c["pname"], i % 2 ? StringData("odd") : StringData());
        for (int i = 0; i < 24; ++i) {
            Obj o = t->create_object();
            keys.push_back(o.get_key());
            o.set(c["i"], int64_t(i % 7 - 3));
            if (i % 3)
                o.set(c["i?"], int64_t(i * 100));
            o.set(c["b"], i % 2 == 0);
            if (i % 4)
                o.set(c["b?"], i % 3 == 0);
            if (i % 5)
                o.set(c["f?"], float(i) / 4);
            if (i % 2)
                o.set(c["d?"], double(i) * -1.5);
            o.set(c["s"], StringData(words[i % 5]));
            if (i % 3 != 1)
                o.set(c["s?"], StringData(i % 2 ? "x" : "y"));
            if (i % 4 == 1)
                o.set(c["bin?"], BinaryData("b\0in", 4));
            if (i % 2 == 0)
                o.set(c["ts?"], Timestamp(1000 + i, i));
            if (i % 3 == 2)
                o.set(c["dec?"], Decimal128(i) / Decimal128(8));
            char hex[25];
            std::snprintf(hex, sizeof hex, "%024x", i % 6);
            o.set(c["oid"], ObjectId(hex));
            if (i % 2)
                o.set(c["oid?"], ObjectId(hex));
            char us[37];
            std::snprintf(us, sizeof us, "00000000-0000-0000-0000-%012x", i % 5);
            o.set(c["uuid"], UUID(us));
            if (i % 3 == 0)
                o.set(c["uuid?"], UUID(us));
            switch (i % 4) {
                case 0: o.set(c["m?"], Mixed(int64_t(i))); break;
                case 1: o.set(c["m?"], Mixed("mx")); break;
                case 2: o.set(c["m?"], Mixed(2.5)); break;
                default: break;
            }
            o.set(c["link"], p->get_objkey_from_primary_key(int64_t((i % 6) * 10)));
            if (i % 5 == 0)
                o.create_and_set_linked_object(c["emb"]).set(c["ex"], int64_t(i));
            auto ls = o.get_list<String>(c["ls"]);
            ls.add(words[i % 5]);
            ls.add(words[(i + 2) % 5]);
            o.get_list<Int>(c["li"]).add(i);
            o.get_set<Mixed>(c["sm"]).insert(Mixed(int64_t(i % 3)));
            o.get_dictionary(c["dm"]).insert("k", Mixed(int64_t(i)));
            o.set(c["ft"], StringData(words[(i * 3) % 5]));
        }
    });
    auto json = [&](const char* label, ConstTableRef tt) {
        gr_try(label, [&] {
            std::ostringstream os;
            tt->schema_to_json(os);
            std::printf("    %s\n", os.str().c_str());
        });
    };
    json("schema_to_json P", p);
    json("schema_to_json E", e);
    json("schema_to_json T", t);
    auto ff = [&](const char* label, auto f) {
        gr_try(label, [&] {
            ObjKey k = f();
            std::printf("    -> %lld\n", (long long)k.value);
        });
    };
    ConstTableRef ct = t;
    const ObjectId oid3("000000000000000000000003");
    const UUID uu2("00000000-0000-0000-0000-000000000002");
    for (int pass = 0; pass < 2; ++pass) {
        std::printf("  find_first pass %d\n", pass);
        ff("ff int", [&] { return ct->find_first_int(c["i"], 2); });
        ff("ff int missing", [&] { return ct->find_first_int(c["i"], 99); });
        ff("ff int?", [&] { return ct->find_first_int(c["i?"], 500); });
        ff("ff opt int null", [&] { return ct->find_first(c["i?"], util::Optional<int64_t>()); });
        ff("ff bool", [&] { return ct->find_first_bool(c["b"], false); });
        ff("ff bool?", [&] { return ct->find_first_bool(c["b?"], true); });
        ff("ff opt bool null", [&] { return ct->find_first(c["b?"], util::Optional<bool>()); });
        ff("ff float", [&] { return ct->find_first_float(c["f?"], 0.75f); });
        ff("ff float null pattern", [&] { return ct->find_first_float(c["f?"], null::get_null_float<float>()); });
        ff("ff opt float", [&] { return ct->find_first(c["f?"], util::Optional<float>(1.25f)); });
        ff("ff opt float null", [&] { return ct->find_first(c["f?"], util::Optional<float>()); });
        ff("ff double", [&] { return ct->find_first_double(c["d?"], -4.5); });
        ff("ff opt double null", [&] { return ct->find_first(c["d?"], util::Optional<double>()); });
        ff("ff null template", [&] { return ct->find_first(c["d?"], null()); });
        ff("ff null", [&] { return ct->find_first_null(c["s?"]); });
        ff("ff string", [&] { return ct->find_first_string(c["s"], "delta"); });
        ff("ff string?", [&] { return ct->find_first_string(c["s?"], "x"); });
        ff("ff string null", [&] { return ct->find_first_string(c["s?"], StringData()); });
        ff("ff binary", [&] { return ct->find_first_binary(c["bin?"], BinaryData("b\0in", 4)); });
        ff("ff timestamp", [&] { return ct->find_first_timestamp(c["ts?"], Timestamp(1006, 6)); });
        ff("ff timestamp null", [&] { return ct->find_first_timestamp(c["ts?"], Timestamp()); });
        ff("ff decimal", [&] { return ct->find_first_decimal(c["dec?"], Decimal128(5) / Decimal128(8)); });
        ff("ff object_id", [&] { return ct->find_first_object_id(c["oid"], oid3); });
        ff("ff opt oid", [&] { return ct->find_first(c["oid?"], util::Optional<ObjectId>(oid3)); });
        ff("ff opt oid null", [&] { return ct->find_first(c["oid?"], util::Optional<ObjectId>()); });
        ff("ff uuid", [&] { return ct->find_first_uuid(c["uuid"], uu2); });
        ff("ff opt uuid", [&] { return ct->find_first(c["uuid?"], util::Optional<UUID>(uu2)); });
        ff("ff opt uuid null", [&] { return ct->find_first(c["uuid?"], util::Optional<UUID>()); });
        ff("ff mixed", [&] { return ct->find_first(c["m?"], Mixed(2.5)); });
        ff("ff mixed str", [&] { return ct->find_first(c["m?"], Mixed("mx")); });
        ff("ff link", [&] { return ct->find_first(c["link"], p->get_objkey_from_primary_key(int64_t(30))); });
        ff("ff pk", [&] { return p->find_first_int(p->get_primary_key_column(), 40); });
        ff("ff pk missing", [&] { return p->find_first_int(p->get_primary_key_column(), 41); });
        ff("ff bad column", [&] { return ct->find_first_int(ColKey(), 1); });
        gr_try("counts", [&] {
            std::printf("    int %zu string %zu float %zu double %zu dec %zu dec-null %zu\n", ct->count_int(c["i"], -1),
                        ct->count_string(c["s"], "beta"), ct->count_float(c["f?"], 0.5f),
                        ct->count_double(c["d?"], -1.5), ct->count_decimal(c["dec?"], Decimal128(2) / Decimal128(8)),
                        ct->count_decimal(c["dec?"], Decimal128(realm::null())));
        });
        if (pass == 0) {
            gr_try("add indexes", [&] {
                for (auto n : {"i", "i?", "b", "b?", "s", "s?", "ts?", "oid", "oid?", "uuid", "uuid?", "m?", "ls"})
                    t->add_search_index(c[n]);
                t->add_fulltext_index(c["ft"]);
            });
        }
    }
    auto tv_print = [&](const char* label, auto f) {
        gr_try(label, [&] {
            TableView tv = f();
            std::printf("    n %zu:", tv.size());
            for (size_t i = 0; i < tv.size(); ++i)
                std::printf(" %lld", (long long)tv.get_key(i).value);
            std::printf("\n");
        });
    };
    tv_print("find_all int", [&] { return t->find_all_int(c["i"], 1); });
    tv_print("find_all int const", [&] { return ct->find_all_int(c["i"], 1); });
    tv_print("find_all bool", [&] { return t->find_all_bool(c["b"], true); });
    tv_print("find_all bool const", [&] { return ct->find_all_bool(c["b"], true); });
    tv_print("find_all float", [&] { return t->find_all_float(c["f?"], 1.0f); });
    tv_print("find_all float const", [&] { return ct->find_all_float(c["f?"], 1.0f); });
    tv_print("find_all double", [&] { return t->find_all_double(c["d?"], -1.5); });
    tv_print("find_all double const", [&] { return ct->find_all_double(c["d?"], -1.5); });
    tv_print("find_all string", [&] { return t->find_all_string(c["s"], "alpha"); });
    tv_print("find_all string const", [&] { return ct->find_all_string(c["s"], "alpha"); });
    tv_print("find_all null", [&] { return t->find_all_null(c["s?"]); });
    tv_print("find_all null const", [&] { return ct->find_all_null(c["i?"]); });
    tv_print("find_all binary", [&] { return t->find_all_binary(c["bin?"], BinaryData("b\0in", 4)); });
    tv_print("find_all binary const", [&] { return ct->find_all_binary(c["bin?"], BinaryData()); });
    tv_print("find_all fulltext", [&] { return ct->find_all_fulltext(c["ft"], "beta"); });
    tv_print("find_all fulltext no index", [&] { return ct->find_all_fulltext(c["s?"], "x"); });
    tv_print("sorted col", [&] { return t->get_sorted_view(c["i"], false); });
    tv_print("sorted col const", [&] { return ct->get_sorted_view(c["s"], true); });
    tv_print("sorted desc", [&] { return t->get_sorted_view(SortDescriptor({{c["s"]}, {c["i"]}}, {true, false})); });
    tv_print("sorted desc const", [&] { return ct->get_sorted_view(SortDescriptor({{c["d?"]}}, {false})); });
    tv_print("sorted bad col", [&] { return t->get_sorted_view(ColKey(), true); });
    gr_try("where dictionary", [&] {
        auto d = t->get_object(keys[3]).get_dictionary(c["dm"]);
        auto q = t->where(d);
        std::printf("    count %zu\n", q.count());
    });
    gr_try("enumerate", [&] {
        std::printf("    before %d unique %zu\n", t->is_enumerated(c["s"]), t->get_num_unique_values(c["s"]));
        t->enumerate_string_column(c["s"]);
        t->enumerate_string_column(c["s"]);
        t->enumerate_string_column(c["ls"]);
        t->enumerate_string_column(c["i"]);
        std::printf("    after %d unique %zu other %zu\n", t->is_enumerated(c["s"]), t->get_num_unique_values(c["s"]),
                    t->get_num_unique_values(c["s?"]));
    });
    gr_try("enumerate bad column", [&] { t->enumerate_string_column(ColKey()); });
    gr_try("incoming links", [&] {
        for (auto tt : {p, e, t}) {
            auto v = tt->get_incoming_link_columns();
            std::printf("    %zu:", v.size());
            for (auto& [tk, ck] : v)
                std::printf(" %u/%llx", tk.value, (unsigned long long)ck.value);
            std::printf("\n");
        }
    });
    gr_try("backlink origin", [&] {
        auto r1 = p->find_backlink_origin("class_T", "link");
        auto r2 = p->find_backlink_origin("class_T", "nope");
        auto r3 = p->find_backlink_origin("class_X", "link");
        std::printf("    %d %s %llx | %d | %d\n", bool(r1), r1 ? r1->first->get_name().data() : "-",
                    r1 ? (unsigned long long)r1->second.value : 0ull, bool(r2), bool(r3));
    });
    gr_try("opposite column", [&] {
        std::printf("    %llx %llx %llx\n", (unsigned long long)t->find_opposite_column(c["link"]).value,
                    (unsigned long long)p->find_opposite_column(c["link"]).value,
                    (unsigned long long)p->find_opposite_column(ColKey()).value);
    });
    gr_try("is_list", [&] {
        std::printf("    %d %d %d\n", t->is_list(c["ls"]), t->is_list(c["i"]), t->is_list(c["dm"]));
    });
    gr_try("global keys", [&] {
        Obj a = g->create_object(GlobalKey(7, 3));
        Obj b = g->create_object(GlobalKey(7, 3));
        std::printf("    %lld %lld\n", (long long)a.get_key().value, (long long)b.get_key().value);
        std::printf("    objkey %lld %lld %lld\n", (long long)g->get_objkey(GlobalKey(7, 3)).value,
                    (long long)g->get_objkey(GlobalKey(8, 3)).value,
                    (long long)g->get_objkey(GlobalKey(uint64_t(1) << 40, 3)).value);
        ObjKey tk = g->get_objkey_from_global_key(GlobalKey(9, 4));
        std::printf("    tombstone %lld unres %d n %zu\n", (long long)tk.value, tk.is_unresolved(), g->nb_unresolved());
        ObjKey ek = g->get_objkey_from_global_key(GlobalKey(7, 3));
        std::printf("    existing %lld\n", (long long)ek.value);
        Obj rez = g->create_object(GlobalKey(9, 4), {{c["gx"], int64_t(5)}});
        std::printf("    resurrected %lld n %zu size %zu\n", (long long)rez.get_key().value, g->nb_unresolved(), g->size());
    });
    gr_try("global key on pk table", [&] { p->create_object(GlobalKey(1, 1)); });
    gr_try("global key on embedded", [&] { e->create_object(GlobalKey(1, 1)); });
    gr_try("create_objects", [&] {
        std::vector<ObjKey> ks;
        g->create_objects(5, ks);
        g->create_objects(std::vector<ObjKey>{ObjKey(1000), ObjKey(1001)});
        std::printf("    %zu:", ks.size());
        for (auto k : ks)
            std::printf(" %lld", (long long)k.value);
        std::printf(" size %zu\n", g->size());
    });
    gr_try("remove_object_recursive", [&] {
        t->remove_object_recursive(keys[0]);
        p->remove_object_recursive(p->get_objkey_from_primary_key(int64_t(50)));
        std::printf("    t %zu p %zu e %zu\n", t->size(), p->size(), e->size());
    });
    gr_try("dump_objects", [&] {
        std::cout.flush();
        g->dump_objects();
        std::cout.flush();
    });
    auto agg = [&](const char* label, ColKey col) {
        gr_try(label, [&] {
            ObjKey mk, xk;
            size_t cnt = 0;
            auto mn = t->min(col, &mk);
            auto mx = t->max(col, &xk);
            auto sm = t->sum(col);
            auto av = t->avg(col, &cnt);
            std::ostringstream os;
            os << (mn ? *mn : Mixed("none")) << "@" << mk.value << " " << (mx ? *mx : Mixed("none")) << "@" << xk.value
               << " " << (sm ? *sm : Mixed("none")) << " " << (av ? *av : Mixed("none")) << " n " << cnt;
            std::printf("    %s\n", os.str().c_str());
        });
    };
    for (auto n : {"i", "i?", "f?", "d?", "dec?", "ts?", "m?", "s"})
        agg(n, c[n]);
    gr_try("nullability int", [&] {
        ColKey k = t->set_nullability(c["i"], true, false);
        std::printf("    %llx nullable %d\n", (unsigned long long)k.value, t->is_nullable(k));
        c["i"] = t->set_nullability(k, false, true);
        std::printf("    back %llx\n", (unsigned long long)c["i"].value);
    });
    gr_try("nullability string? throw", [&] { t->set_nullability(c["s?"], false, true); });
    gr_try("nullability string? nothrow", [&] {
        c["s?"] = t->set_nullability(c["s?"], false, false);
        std::printf("    ff empty %lld\n", (long long)t->find_first_string(c["s?"], "").value);
    });
    gr_try("nullability list", [&] {
        c["li?"] = t->set_nullability(c["li?"], false, false);
        c["li"] = t->set_nullability(c["li"], true, false);
        std::printf("    %d %d\n", t->is_nullable(c["li?"]), t->is_nullable(c["li"]));
    });
    gr_try("nullability others", [&] {
        for (auto n : {"b?", "f?", "d?", "bin?", "ts?", "dec?", "oid?", "uuid?"})
            c[n] = t->set_nullability(c[n], false, false);
        for (auto n : {"oid", "uuid", "b"})
            c[n] = t->set_nullability(c[n], true, false);
    });
    gr_try("nullability same", [&] { t->set_nullability(c["s"], false, false); });
    gr_try("nullability pk", [&] { p->set_nullability(p->get_primary_key_column(), true, false); });
    gr_try("set pk", [&] {
        g->set_primary_key_column(c["gx"]);
    });
    gr_try("set pk unique", [&] {
        auto k = t->add_column(type_Int, "u");
        int64_t v = 0;
        for (auto o : *t)
            o.set(k, v++);
        t->set_primary_key_column(k);
        std::printf("    pk %llx\n", (unsigned long long)t->get_primary_key_column().value);
        t->set_primary_key_column(ColKey());
    });
    gr_try("table equality", [&] {
        std::printf("    %d %d\n", *t == *t, *t == *g);
    });
    gr_try("table equality multi-leaf", [&] {
        // > 256 rows: the iterator loads a second leaf while comparing.
        auto m1 = tr->add_table("class_M1");
        auto m2 = tr->add_table("class_M2");
        auto x1 = m1->add_column(type_Int, "x");
        auto x2 = m2->add_column(type_Int, "x");
        for (int i = 0; i < 600; ++i) {
            m1->create_object(ObjKey(i)).set(x1, int64_t(i * 3));
            m2->create_object(ObjKey(i)).set(x2, int64_t(i == 599 ? -1 : i * 3));
        }
        std::printf("    self %d other %d\n", *m1 == *m1, *m1 == *m2);
        m2->get_object(ObjKey(599)).set(x2, int64_t(599 * 3));
        std::printf("    equal copy %d\n", *m1 == *m2);
    });
    gr_try("schema after", [&] {
        std::ostringstream os;
        t->schema_to_json(os);
        std::printf("    %s\n", os.str().c_str());
    });
    gr_try("free-standing", [&] {
        Table ft;
        auto x = ft.add_column(type_Int, "x");
        auto s = ft.add_column(type_String, "s", true);
        for (int i = 0; i < 5; ++i)
            ft.create_object().set(x, int64_t(i * i)).set(s, i % 2 ? StringData("q") : StringData());
        ft.add_search_index(s);
        std::printf("    size %zu ff %lld count %zu\n", ft.size(), (long long)ft.find_first_int(x, 9).value,
                    ft.count_string(s, "q"));
        std::ostringstream os;
        ft.schema_to_json(os);
        std::printf("    %s\n", os.str().c_str());
    });
    gr_try("remove index and clear", [&] {
        t->remove_search_index(c["s"]);
        t->remove_search_index(c["ls"]);
        t->verify();
        t->clear();
        std::printf("    size %zu\n", t->size());
    });
    tr->commit();
    tr.reset();
    db.reset();
    DB::delete_files(path, nullptr, true);
}

void table_checks()
{
    std::printf("table:\n");
    std::fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) {
        check(false, "table fork");
        return;
    }
    if (pid == 0) {
        if (personality(ADDR_NO_RANDOMIZE) == -1)
            _exit(126);
        setenv("RTBL_CHILD", "1", 1);
        setenv("GLIBC_TUNABLES", "glibc.malloc.tcache_count=0", 1);
        execl("/proc/self/exe", "unwind_probe", static_cast<char*>(nullptr));
        _exit(127);
    }
    int st = 0;
    pid_t w;
    do {
        w = waitpid(pid, &st, 0);
    } while (w < 0 && errno == EINTR);
    check(w == pid && WIFEXITED(st) && WEXITSTATUS(st) == 0, "table child");
}

// ---------------------------------------------------------------------------
// list.cpp (unit 101): Lst<T> for every element type through the LstBase
// vtable (the slots are Rust in the hybrid), the typed members through
// volatile pointers to members (GCC would inline the header bodies), the
// string index kept in step by Lst<StringData>, Lst<Mixed> with nested
// collections, assignment and JSON, and LnkLst (sorted views, unresolved
// links, embedded targets, target removal). Every step prints its allocation
// count and hash; the file is hashed at the end, so this runs in a child
// without ASLR (see group_writer_checks).

static std::string lst_any(const realm::Mixed& m)
{
    std::ostringstream os;
    os << m;
    return os.str();
}

static void lst_print(const char* tag, const realm::CollectionBase& l)
{
    std::printf("    %s size %zu:", tag, l.size());
    for (size_t i = 0; i < l.size(); ++i)
        std::printf(" %s", lst_any(l.get_any(i)).c_str());
    std::printf("\n");
}

static void lst_aggs(const realm::CollectionBase& l)
{
    size_t n1 = 77, n2 = 77, n3 = 77, n4 = 77;
    auto mn = l.min(&n1);
    auto mx = l.max(&n2);
    auto sm = l.sum(&n3);
    auto av = l.avg(&n4);
    auto show = [](const std::optional<realm::Mixed>& m) {
        return m ? lst_any(*m) : std::string("none");
    };
    std::printf("    aggs min %s@%zu max %s@%zu sum %s/%zu avg %s/%zu\n", show(mn).c_str(), n1, show(mx).c_str(), n2,
                show(sm).c_str(), n3, show(av).c_str(), n4);
    auto mn0 = l.min(nullptr);
    auto av0 = l.avg(nullptr);
    std::printf("    aggs (no ndx) min %s avg %s\n", show(mn0).c_str(), show(av0).c_str());
}

static void lst_order(const realm::CollectionBase& l)
{
    std::vector<size_t> idx(12, 0);
    l.sort(idx, true);
    std::printf("    sort asc:");
    for (auto i : idx)
        std::printf(" %zu", i);
    l.sort(idx, false);
    std::printf(" desc:");
    for (auto i : idx)
        std::printf(" %zu", i);
    l.distinct(idx, std::nullopt);
    std::printf(" distinct:");
    for (auto i : idx)
        std::printf(" %zu", i);
    l.distinct(idx, false);
    std::printf(" distinct desc:");
    for (auto i : idx)
        std::printf(" %zu", i);
    std::printf("\n");
}

static void lst_json(const char* tag, const realm::CollectionBase& l)
{
    std::ostringstream os;
    l.to_json(os, realm::output_mode_json, [&](const realm::Mixed& m) {
        os << "<link " << lst_any(m) << ">";
    });
    std::printf("    %s json %s\n", tag, os.str().c_str());
}

// Drives one list column through the virtual interface.
static void lst_generic(realm::Obj o, realm::ColKey ck, const char* name, const std::vector<realm::Mixed>& vals,
                        bool nullable)
{
    using namespace realm;
    std::printf("  [%s]\n", name);
    auto lp = o.get_listbase_ptr(ck);
    LstBase& l = *lp;
    gr_try("insert_any", [&] {
        for (auto& v : vals)
            l.insert_any(l.size(), v);
        l.insert_any(0, vals[2]);
        l.set_any(1, vals[0]);
        std::printf("    type %d find %zu %zu null0 %d\n", int(l.get_data_type()), l.find_any(vals[1]),
                    l.find_any(vals[3]), int(l.is_null(0)));
        lst_print("after insert", l);
    });
    gr_try("nulls", [&] {
        if (nullable) {
            l.insert_null(2);
            l.set_null(0);
            std::printf("    find null %zu\n", l.find_any(Mixed()));
        }
        else {
            l.set_null(0);
        }
    });
    gr_try("insert_any null", [&] {
        l.insert_any(0, Mixed());
    });
    gr_try("move swap", [&] {
        l.move(0, l.size() - 1);
        l.move(l.size() - 1, 1);
        l.swap(0, 2);
        l.swap(1, 1);
        lst_print("moved", l);
    });
    gr_try("aggregates", [&] {
        lst_aggs(l);
        lst_order(l);
    });
    gr_try("json", [&] {
        lst_json("list", l);
    });
    gr_try("clone", [&] {
        auto c = l.clone();
        auto cc = l.clone_collection();
        std::printf("    clone %zu %zu %d\n", c->size(), cc->size(), int(cc->get_collection_type()));
    });
    gr_try("resize", [&] {
        size_t n = l.size();
        l.resize(n + 2);
        lst_print("grown", l);
        l.resize(3);
        lst_print("shrunk", l);
        l.remove(0, 1);
        l.remove(1, 1);
        lst_print("removed", l);
    });
    gr_try("get out of range", [&] {
        (void)l.get_any(42);
    });
    gr_try("set out of range", [&] {
        l.set_any(42, vals[0]);
    });
    gr_try("insert out of range", [&] {
        l.insert_any(42, vals[0]);
    });
    gr_try("move out of range", [&] {
        l.move(0, 42);
    });
    gr_try("swap out of range", [&] {
        l.swap(42, 0);
    });
    gr_try("wrong type", [&] {
        l.insert_any(0, Mixed(ObjectId()));
    });
    gr_try("clear", [&] {
        l.clear();
        lst_aggs(l);
        lst_print("cleared", l);
        l.insert_any(0, vals[1]);
    });
}

template <class T>
static void lst_typed(realm::Obj o, realm::ColKey ck, T a, T b)
{
    using namespace realm;
    using L = Lst<T>;
    void (L::*volatile add)(T) = &L::add;
    void (L::*volatile ins)(size_t, T) = &L::insert;
    T (L::*volatile set)(size_t, T) = &L::set;
    T (L::*volatile get)(size_t) const = &L::get;
    size_t (L::*volatile ff)(const T&) const = &L::find_first;
    T (L::*volatile rem)(size_t) = &L::remove;
    size_t (L::*volatile sz)() const = &L::size;
    gr_try("typed", [&] {
        L l = o.get_list<T>(ck);
        (l.*add)(a);
        (l.*ins)(0, b);
        T old = (l.*set)(1, b);
        std::printf("    typed size %zu old %s get %s find %zu %zu\n", (l.*sz)(), lst_any(Mixed(old)).c_str(),
                    lst_any(Mixed((l.*get)(0))).c_str(), (l.*ff)(b), (l.*ff)(a));
        T r = (l.*rem)(0);
        std::printf("    typed removed %s size %zu\n", lst_any(Mixed(r)).c_str(), (l.*sz)());
    });
}

static void lst_child()
{
    using namespace realm;
    mallopt(M_PERTURB, 0x5a);
    g_gr_dir = "/nonexistent";
    const std::string path = "/tmp/unwind_lst_probe.realm";
    DB::delete_files(path, nullptr, true);
    auto db = DB::create(make_in_realm_history(), path);
    auto tr = db->start_write();
    TableRef p, t, e;
    std::map<std::string, ColKey> c;
    gr_try("schema", [&] {
        p = tr->add_table_with_primary_key("class_P", type_Int, "id");
        c["pn"] = p->add_column(type_String, "pn");
        e = tr->add_table("class_E", Table::Type::Embedded);
        c["ex"] = e->add_column(type_Int, "ex");
        t = tr->add_table("class_T");
        c["li"] = t->add_column_list(type_Int, "li");
        c["li?"] = t->add_column_list(type_Int, "li?", true);
        c["lb"] = t->add_column_list(type_Bool, "lb");
        c["lb?"] = t->add_column_list(type_Bool, "lb?", true);
        c["lf"] = t->add_column_list(type_Float, "lf");
        c["lf?"] = t->add_column_list(type_Float, "lf?", true);
        c["ld"] = t->add_column_list(type_Double, "ld");
        c["ld?"] = t->add_column_list(type_Double, "ld?", true);
        c["ls"] = t->add_column_list(type_String, "ls");
        c["ls?"] = t->add_column_list(type_String, "ls?", true);
        c["lbin"] = t->add_column_list(type_Binary, "lbin");
        c["lbin?"] = t->add_column_list(type_Binary, "lbin?", true);
        c["lts"] = t->add_column_list(type_Timestamp, "lts");
        c["lts?"] = t->add_column_list(type_Timestamp, "lts?", true);
        c["ldec"] = t->add_column_list(type_Decimal, "ldec");
        c["ldec?"] = t->add_column_list(type_Decimal, "ldec?", true);
        c["loid"] = t->add_column_list(type_ObjectId, "loid");
        c["loid?"] = t->add_column_list(type_ObjectId, "loid?", true);
        c["lu"] = t->add_column_list(type_UUID, "lu");
        c["lu?"] = t->add_column_list(type_UUID, "lu?", true);
        c["lm"] = t->add_column_list(type_Mixed, "lm", true);
        c["ll"] = t->add_column_list(*p, "ll");
        c["le"] = t->add_column_list(*e, "le");
        t->add_search_index(c["ls"]);
    });
    std::vector<ObjKey> pk;
    Obj o, o2;
    gr_try("fill", [&] {
        for (int i = 0; i < 6; ++i) {
            Obj po = p->create_object_with_primary_key(int64_t(50 - i * 10));
            po.set(c["pn"], StringData(i % 2 ? "odd" : "even"));
            pk.push_back(po.get_key());
        }
        o = t->create_object();
        o2 = t->create_object();
    });
    auto oid = [](int i) {
        char hex[25];
        std::snprintf(hex, sizeof hex, "%024x", i);
        return ObjectId(hex);
    };
    auto uuid = [](int i) {
        char us[37];
        std::snprintf(us, sizeof us, "00000000-0000-0000-0000-%012x", i);
        return UUID(us);
    };
    const char bin1[] = "b\0in";
    const char bin2[] = "zz";
    for (int pass = 0; pass < 2; ++pass) {
        bool n = pass == 1;
        auto k = [&](const char* base) {
            return c[std::string(base) + (n ? "?" : "")];
        };
        auto nm = [&](const char* base) {
            static std::string s;
            s = std::string(base) + (n ? "?" : "");
            return s.c_str();
        };
        lst_generic(o, k("li"), nm("li"), {Mixed(int64_t(5)), Mixed(int64_t(-3)), Mixed(int64_t(5)), Mixed(int64_t(1000))}, n);
        lst_generic(o, k("lb"), nm("lb"), {Mixed(true), Mixed(false), Mixed(true), Mixed(false)}, n);
        lst_generic(o, k("lf"), nm("lf"), {Mixed(1.5f), Mixed(-0.25f), Mixed(1.5f), Mixed(7.0f)}, n);
        lst_generic(o, k("ld"), nm("ld"), {Mixed(2.5), Mixed(-1e10), Mixed(2.5), Mixed(0.125)}, n);
        lst_generic(o, k("ls"), nm("ls"), {Mixed("beta"), Mixed("alpha"), Mixed("beta"), Mixed("")}, n);
        lst_generic(o, k("lbin"), nm("lbin"),
                    {Mixed(BinaryData(bin1, 4)), Mixed(BinaryData(bin2, 2)), Mixed(BinaryData(bin1, 4)), Mixed(BinaryData("", 0))}, n);
        lst_generic(o, k("lts"), nm("lts"),
                    {Mixed(Timestamp(10, 5)), Mixed(Timestamp(-3, 0)), Mixed(Timestamp(10, 5)), Mixed(Timestamp(99, 1))}, n);
        lst_generic(o, k("ldec"), nm("ldec"),
                    {Mixed(Decimal128("1.25")), Mixed(Decimal128(-7)), Mixed(Decimal128("1.25")), Mixed(Decimal128("1e3"))}, n);
        lst_generic(o, k("loid"), nm("loid"), {Mixed(oid(3)), Mixed(oid(1)), Mixed(oid(3)), Mixed(oid(9))}, n);
        lst_generic(o, k("lu"), nm("lu"), {Mixed(uuid(3)), Mixed(uuid(1)), Mixed(uuid(3)), Mixed(uuid(9))}, n);
    }
    gr_try("fresh aggregates", [&] {
        Obj o3 = t->create_object();
        for (const char* n : {"li", "li?", "lf?", "ld", "lts?", "ldec", "lm", "loid?"}) {
            auto lp = o3.get_listbase_ptr(c[n]);
            std::printf("    %s size %zu\n", n, lp->size());
            lst_aggs(*lp);
            std::vector<size_t> idx(3, 0);
            lp->sort(idx, true);
            lp->distinct(idx, std::nullopt);
            std::printf("    sorted %zu\n", idx.size());
        }
        o3.remove();
    });
    std::printf("  [typed]\n");
    lst_typed<int64_t>(o2, c["li"], 4, 9);
    lst_typed<std::optional<int64_t>>(o2, c["li?"], std::optional<int64_t>(4), std::nullopt);
    lst_typed<bool>(o2, c["lb"], true, false);
    lst_typed<double>(o2, c["ld"], 1.0, -2.0);
    lst_typed<StringData>(o2, c["ls"], StringData("q"), StringData("r"));
    lst_typed<Timestamp>(o2, c["lts"], Timestamp(1, 1), Timestamp(2, 2));
    lst_typed<ObjectId>(o2, c["loid"], oid(7), oid(8));
    lst_typed<UUID>(o2, c["lu"], uuid(7), uuid(8));
    lst_typed<Decimal128>(o2, c["ldec"], Decimal128(3), Decimal128(4));
    gr_try("string index", [&] {
        auto l = o2.get_list<StringData>(c["ls"]);
        l.add("idx");
        l.insert(0, "idx");
        l.set(1, "other");
        std::printf("    idx count %zu other %zu\n", t->where().equal(c["ls"], "idx").count(),
                    t->where().equal(c["ls"], "other").count());
        l.remove(0);
        l.clear();
        std::printf("    idx count %zu\n", t->where().equal(c["ls"], "idx").count());
    });
    std::printf("  [mixed]\n");
    lst_generic(o, c["lm"], "lm", {Mixed(int64_t(5)), Mixed("str"), Mixed(2.5), Mixed(true)}, true);
    gr_try("mixed nested", [&] {
        auto l = o2.get_list<Mixed>(c["lm"]);
        l.add(int64_t(1));
        l.insert_collection(0, CollectionType::List);
        l.insert_collection(1, CollectionType::Dictionary);
        auto inner = l.get_list(0);
        inner->add(Mixed("in"));
        inner->insert_collection(1, CollectionType::List);
        inner->get_list(1)->add(Mixed(int64_t(42)));
        auto d = l.get_dictionary(1);
        d->insert("k", Mixed(3.5));
        l.add(Mixed(ObjLink(p->get_key(), pk[1])));
        l.add(Mixed(pk[2]));
        lst_print("nested", l);
        lst_json("nested", l);
        lst_aggs(l);
        lst_order(l);
        std::printf("    find link %zu path size %zu\n", l.find_any(Mixed(ObjLink(p->get_key(), pk[1]))),
                    l.get_path().path_from_top.size());
        l.set_collection(2, CollectionType::List);
        l.get_list(2)->add(Mixed("replaced"));
        lst_print("set_collection", l);
    });
    gr_try("mixed assign", [&] {
        Lst<Mixed> a = o2.get_list<Mixed>(c["lm"]);
        Lst<Mixed> b = o.get_list<Mixed>(c["lm"]);
        std::printf("    sizes %zu %zu\n", a.size(), b.size());
        b = a;
        std::printf("    copy-assigned %zu\n", b.size());
        Lst<Mixed> m = o.get_list<Mixed>(c["lm"]);
        m = std::move(a);
        std::printf("    move-assigned %zu\n", m.size());
        m.remove(0);
        std::printf("    after remove %zu %zu\n", m.size(), b.size());
    });
    gr_try("mixed nested errors", [&] {
        auto l = o2.get_list<Mixed>(c["lm"]);
        (void)l.get_list(l.size() - 1);
    });
    std::printf("  [links]\n");
    gr_try("linklist", [&] {
        auto ll = o.get_linklist(c["ll"]);
        for (int i = 0; i < 5; ++i)
            ll.add(pk[(i * 3) % 6]);
        ll.insert(0, pk[4]);
        ll.set(1, pk[5]);
        lst_print("links", ll);
        std::printf("    find %zu\n", ll.find_first(pk[4]));
        auto tv = ll.get_sorted_view(c["pn"], false);
        std::printf("    sorted by pn desc:");
        for (size_t i = 0; i < tv.size(); ++i)
            std::printf(" %lld", (long long)tv.get_key(i).value);
        auto tv2 = ll.get_sorted_view(SortDescriptor({{p->get_primary_key_column()}}, {true}));
        std::printf("\n    sorted by id:");
        for (size_t i = 0; i < tv2.size(); ++i)
            std::printf(" %lld", (long long)tv2.get_key(i).value);
        std::printf("\n");
        lst_json("links", ll);
    });
    gr_try("unresolved", [&] {
        p->invalidate_object(pk[4]);
        auto ll = o.get_linklist(c["ll"]);
        lst_print("after invalidate", ll);
        std::printf("    has unresolved %d size %zu\n", int(ll.has_unresolved()), ll.size());
        p->create_object_with_primary_key(int64_t(10));
        auto ll2 = o.get_linklist(c["ll"]);
        lst_print("resurrected", ll2);
    });
    gr_try("remove target", [&] {
        auto ll = o.get_linklist(c["ll"]);
        ll.remove_target_row(0);
        lst_print("target removed", ll);
        std::printf("    P size %zu\n", p->size());
        ll.remove(0);
        ll.remove_all_target_rows();
        std::printf("    P size %zu ll %zu\n", p->size(), ll.size());
    });
    gr_try("linklist out of range", [&] {
        auto ll = o.get_linklist(c["ll"]);
        ll.set(9, ObjKey());
    });
    gr_try("embedded", [&] {
        auto le = o.get_linklist(c["le"]);
        for (int i = 0; i < 3; ++i)
            le.create_and_insert_linked_object(le.size()).set(c["ex"], int64_t(i * 11));
        le.create_and_set_linked_object(1).set(c["ex"], int64_t(-1));
        std::printf("    E size %zu le %zu\n", e->size(), le.size());
        le.move(0, 2);
        le.remove(0);
        std::printf("    E size %zu le %zu\n", e->size(), le.size());
        le.clear();
        std::printf("    E size %zu\n", e->size());
    });
    gr_try("not a list", [&] {
        Lst<int64_t> bad(o, p->get_primary_key_column());
    });
    gr_try("json rows", [&] {
        std::ostringstream os;
        o.to_json(os);
        o2.to_json(os);
        std::printf("    %s\n", os.str().c_str());
    });
    gr_try("commit and hash", [&] {
        tr->commit_and_continue_as_read();
        tr->verify();
        BinaryData m = tr->write_to_mem();
        std::printf("    image %zu fnv %016llx\n", m.size(), (unsigned long long)gr_bytes_fnv(m.data(), m.size()));
        delete[] m.data();
    });
    tr.reset();
    db.reset();
    DB::delete_files(path, nullptr, true);
}

void list_checks()
{
    std::printf("list:\n");
    std::fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) {
        check(false, "list fork");
        return;
    }
    if (pid == 0) {
        if (personality(ADDR_NO_RANDOMIZE) == -1)
            _exit(126);
        setenv("RLST_CHILD", "1", 1);
        setenv("GLIBC_TUNABLES", "glibc.malloc.tcache_count=0", 1);
        execl("/proc/self/exe", "unwind_probe", static_cast<char*>(nullptr));
        _exit(127);
    }
    int st = 0;
    pid_t w;
    do {
        w = waitpid(pid, &st, 0);
    } while (w < 0 && errno == EINTR);
    check(w == pid && WIFEXITED(st) && WEXITSTATUS(st) == 0, "list child");
}

// --- query.cpp ---
// Every Query member the hybrid takes from Rust: the builders against each
// column type (and their type-mismatch errors), grouping, find / find_all /
// count with and without conditions, indexes, views and orderings, the
// aggregates, the descriptions, the version bookkeeping and the debug log
// lines (durations masked). Each step prints its allocation count and hash.
namespace {
struct QryLogger : realm::util::Logger {
    void do_log(const realm::util::LogCategory& cat, Level level, const std::string& msg) override
    {
        if (cat.get_name() != "Realm.Storage.Query")
            return;
        // Drop "DB: <hash> Thread <id>: ".
        std::string m = msg;
        auto t = m.find(" Thread ");
        if (m.rfind("DB: ", 0) == 0 && t != std::string::npos) {
            auto c = m.find(": ", t);
            if (c != std::string::npos)
                m = m.substr(c + 2);
        }
        auto d = m.find("Duration: ");
        if (d != std::string::npos) {
            auto e = m.find(" us", d);
            m = m.substr(0, d + 10) + "N" + (e == std::string::npos ? "" : m.substr(e));
        }
        std::printf("    log %d %s\n", int(level), m.c_str());
    }
};

std::string qy_opt(const std::optional<realm::Mixed>& m)
{
    if (!m)
        return "none";
    std::ostringstream os;
    os << *m;
    return os.str();
}
} // namespace

// With query logging on, the formatted messages hold the real durations, so
// their allocation sizes vary from run to run: those steps print no alloc hash.
static bool g_qy_nohash = false;

template <class F>
static void qy_try(const char* label, F f)
{
    if (!g_qy_nohash) {
        gr_try(label, f);
        return;
    }
    try {
        f();
        std::printf("  %s: ok\n", label);
    }
    catch (const realm::Exception& e) {
        std::printf("  %s: %s code %d what \"%s\"\n", label, typeid(e).name(), int(e.code()), e.what());
    }
}

template <class F>
static void qy_run(const char* label, F build, const std::vector<realm::ColKey>& aggs)
{
    using namespace realm;
    qy_try(label, [&] {
        Query q = build();
        size_t n = q.count();
        ObjKey k = q.find();
        TableView tv = q.find_all();
        TableView tv3 = q.find_all(3);
        std::printf("    count %zu find %lld all %zu first3", n, (long long)k.value, tv.size());
        for (size_t i = 0; i < tv3.size(); ++i)
            std::printf(" %lld", (long long)tv3.get_key(i).value);
        std::printf("\n    desc %s\n", q.get_description().c_str());
        for (auto c : aggs) {
            size_t cnt = 0;
            ObjKey mi, ma;
            auto s = q.sum(c);
            auto a = q.avg(c, &cnt);
            auto lo = q.min(c, &mi);
            auto hi = q.max(c, &ma);
            std::printf("    agg sum %s avg %s n %zu min %s @%lld max %s @%lld\n", qy_opt(s).c_str(), qy_opt(a).c_str(),
                        cnt, qy_opt(lo).c_str(), (long long)mi.value, qy_opt(hi).c_str(), (long long)ma.value);
        }
    });
}

static void qy_child()
{
    using namespace realm;
    using Level = util::Logger::Level;
    mallopt(M_PERTURB, 0x5a);
    g_gr_dir = "/nonexistent";
    const std::string path = "/tmp/unwind_qy_probe.realm";
    DB::delete_files(path, nullptr, true);
    auto logger = std::make_shared<QryLogger>();
    logger->set_level_threshold(util::LogCategory::realm, Level::off);
    DBOptions opts;
    opts.logger = logger;
    auto db = DB::create(make_in_realm_history(), path, opts);
    auto tr = db->start_write();
    TableRef p, t, a;
    std::map<std::string, ColKey> c;
    gr_try("schema", [&] {
        p = tr->add_table_with_primary_key("class_P", type_Int, "id");
        c["pn"] = p->add_column(type_String, "pn");
        t = tr->add_table("class_T");
        c["i"] = t->add_column(type_Int, "i");
        c["i?"] = t->add_column(type_Int, "i?", true);
        c["ix"] = t->add_column(type_Int, "ix");
        c["b"] = t->add_column(type_Bool, "b");
        c["b?"] = t->add_column(type_Bool, "b?", true);
        c["f"] = t->add_column(type_Float, "f");
        c["f?"] = t->add_column(type_Float, "f?", true);
        c["d"] = t->add_column(type_Double, "d");
        c["d?"] = t->add_column(type_Double, "d?", true);
        c["s"] = t->add_column(type_String, "s");
        c["s?"] = t->add_column(type_String, "s?", true);
        c["bin"] = t->add_column(type_Binary, "bin", true);
        c["ts"] = t->add_column(type_Timestamp, "ts", true);
        c["dec"] = t->add_column(type_Decimal, "dec", true);
        c["oid"] = t->add_column(type_ObjectId, "oid", true);
        c["u"] = t->add_column(type_UUID, "u", true);
        c["m"] = t->add_column(type_Mixed, "m", true);
        c["l"] = t->add_column(*p, "l");
        c["ll"] = t->add_column_list(*p, "ll");
        c["li"] = t->add_column_list(type_Int, "li");
        c["ft"] = t->add_column(type_String, "ft");
        t->add_search_index(c["ix"]);
        t->add_search_index(c["s"]);
        t->add_fulltext_index(c["ft"]);
        a = tr->add_table("class_A", Table::Type::TopLevelAsymmetric);
        a->add_column(type_Int, "x");
    });
    std::vector<ObjKey> pk;
    std::vector<ObjKey> tk;
    gr_try("fill", [&] {
        for (int i = 0; i < 5; ++i) {
            Obj po = p->create_object_with_primary_key(int64_t(100 + i));
            po.set(c["pn"], StringData(i % 2 ? "odd" : "even"));
            pk.push_back(po.get_key());
        }
        static const char* words[] = {"alpha", "Beta", "gamma delta", "ALPHA", "beta"};
        for (int i = 0; i < 300; ++i) {
            Obj o = t->create_object();
            tk.push_back(o.get_key());
            o.set(c["i"], int64_t(i % 17 - 5));
            if (i % 3)
                o.set(c["i?"], int64_t(i % 7));
            o.set(c["ix"], int64_t(i % 11));
            o.set(c["b"], i % 2 == 0);
            if (i % 4)
                o.set(c["b?"], i % 3 == 0);
            o.set(c["f"], float(i % 9) * 0.5f - 1.0f);
            if (i % 5)
                o.set(c["f?"], float(i % 6));
            o.set(c["d"], double(i % 13) * 0.25);
            if (i % 2)
                o.set(c["d?"], double(i % 8) - 3.0);
            o.set(c["s"], StringData(words[i % 5]));
            if (i % 3)
                o.set(c["s?"], StringData(words[(i + 1) % 5]));
            std::string bs = std::string("b") + char('a' + i % 4);
            if (i % 2)
                o.set(c["bin"], BinaryData(bs.data(), bs.size()));
            if (i % 3)
                o.set(c["ts"], Timestamp(i % 10, i % 3));
            if (i % 2)
                o.set(c["dec"], Decimal128(i % 9));
            char hex[25];
            std::snprintf(hex, sizeof hex, "%024x", i % 6);
            if (i % 4)
                o.set(c["oid"], ObjectId(hex));
            char us[37];
            std::snprintf(us, sizeof us, "00000000-0000-0000-0000-%012x", i % 5);
            if (i % 5)
                o.set(c["u"], UUID(us));
            switch (i % 6) {
                case 0: o.set(c["m"], Mixed(int64_t(i % 9))); break;
                case 1: o.set(c["m"], Mixed(StringData("mix"))); break;
                case 2: o.set(c["m"], Mixed(double(i % 4))); break;
                case 3: o.set(c["m"], Mixed(ObjLink(p->get_key(), pk[i % 5]))); break;
                case 4: break;
                default: o.set(c["m"], Mixed(true)); break;
            }
            if (i % 3 == 0)
                o.set(c["l"], pk[i % 5]);
            if (i % 50 == 0) {
                auto ll = o.get_linklist(c["ll"]);
                ll.add(pk[0]);
                ll.add(pk[2]);
            }
            o.set(c["ft"], StringData(i % 2 ? "quick brown fox" : "lazy dog"));
        }
    });
    auto T = [&] { return t->where(); };
    std::vector<ColKey> num = {c["i"], c["i?"], c["f"], c["d?"], c["dec"], c["ts"], c["m"]};

    // No conditions, then one condition per column type.
    qy_run("all", [&] { return T(); }, num);
    qy_run("int ==", [&] { return Query(T().equal(c["i"], int64_t(3))); }, num);
    qy_run("int != (int)", [&] { return Query(T().not_equal(c["i"], 3)); }, {c["i"]});
    qy_run("int >", [&] { return Query(T().greater(c["i"], int64_t(5))); }, {c["d"]});
    qy_run("int <", [&] { return Query(T().less(c["i"], 0)); }, {c["d"]});
    qy_run("int >=", [&] { return Query(T().greater_equal(c["i"], int64_t(10))); }, {});
    qy_run("int <= max", [&] { return Query(T().less_equal(c["i"], std::numeric_limits<int64_t>::max())); }, {});
    qy_run("int >= min", [&] { return Query(T().greater_equal(c["i"], std::numeric_limits<int64_t>::min())); }, {});
    qy_run("int between", [&] { return Query(T().between(c["i"], int64_t(-2), int64_t(2))); }, {c["i"]});
    qy_run("int between (int)", [&] { return Query(T().between(c["i"], 1, 3)); }, {});
    qy_run("int? == null", [&] { return Query(T().equal(c["i?"], realm::null())); }, {c["i"]});
    qy_run("int? >", [&] { return Query(T().greater(c["i?"], int64_t(4))); }, {c["i?"]});
    qy_run("int? between", [&] { return Query(T().between(c["i?"], int64_t(1), int64_t(3))); }, {});
    qy_run("int? == mixed", [&] { return Query(T().equal(c["i?"], Mixed(int64_t(2)))); }, {});
    qy_run("indexed ==", [&] { return Query(T().equal(c["ix"], int64_t(4))); }, {c["i"], c["d"]});
    qy_run("indexed == and", [&] { return Query(T().equal(c["ix"], int64_t(4)).greater(c["i"], int64_t(0))); }, {c["i"]});
    qy_run("bool ==", [&] { return Query(T().equal(c["b"], true)); }, {});
    qy_run("bool? != null", [&] { return Query(T().not_equal(c["b?"], realm::null())); }, {});
    qy_run("bool? == mixed", [&] { return Query(T().equal(c["b?"], Mixed(false))); }, {});
    qy_run("float >", [&] { return Query(T().greater(c["f"], 1.0f)); }, {c["f"]});
    qy_run("float between", [&] { return Query(T().between(c["f"], -0.5f, 1.5f)); }, {c["f"]});
    qy_run("float? == null", [&] { return Query(T().equal(c["f?"], realm::null())); }, {});
    qy_run("double <=", [&] { return Query(T().less_equal(c["d"], 1.0)); }, {c["d"]});
    qy_run("double between", [&] { return Query(T().between(c["d"], 0.5, 2.0)); }, {});
    qy_run("double? ==", [&] { return Query(T().equal(c["d?"], -1.0)); }, {});
    qy_run("string ==", [&] { return Query(T().equal(c["s"], StringData("Beta"))); }, {c["i"]});
    qy_run("string == ins", [&] { return Query(T().equal(c["s"], StringData("beta"), false)); }, {});
    qy_run("string != ins", [&] { return Query(T().not_equal(c["s?"], StringData("ALPHA"), false)); }, {});
    qy_run("string begins", [&] { return Query(T().begins_with(c["s"], StringData("al"), false)); }, {});
    qy_run("string contains", [&] { return Query(T().contains(c["s"], StringData("ta"))); }, {});
    qy_run("string like", [&] { return Query(T().like(c["s"], StringData("*a*a"), true)); }, {});
    qy_run("string >", [&] { return Query(T().greater(c["s"], StringData("b"))); }, {});
    qy_run("string? == null", [&] { return Query(T().equal(c["s?"], realm::null())); }, {});
    qy_run("binary ==", [&] { return Query(T().equal(c["bin"], BinaryData("bb", 2))); }, {});
    qy_run("binary contains", [&] { return Query(T().contains(c["bin"], BinaryData("c", 1))); }, {});
    qy_run("timestamp >", [&] { return Query(T().greater(c["ts"], Timestamp(5, 0))); }, {c["ts"]});
    qy_run("timestamp between", [&] { return Query(T().between(c["ts"], Timestamp(2, 0), Timestamp(4, 2))); }, {});
    qy_run("decimal >=", [&] { return Query(T().greater_equal(c["dec"], Decimal128(4))); }, {c["dec"]});
    qy_run("decimal between", [&] { return Query(T().between(c["dec"], Decimal128(2), Decimal128(6))); }, {c["dec"]});
    qy_run("oid ==", [&] { return Query(T().equal(c["oid"], ObjectId("000000000000000000000003"))); }, {});
    qy_run("oid >", [&] { return Query(T().greater(c["oid"], ObjectId("000000000000000000000002"))); }, {});
    qy_run("uuid !=", [&] { return Query(T().not_equal(c["u"], UUID("00000000-0000-0000-0000-000000000002"))); }, {});
    qy_run("mixed ==", [&] { return Query(T().equal(c["m"], Mixed(int64_t(3)))); }, {c["m"]});
    qy_run("mixed > str", [&] { return Query(T().greater(c["m"], Mixed(StringData("a")))); }, {});
    qy_run("mixed contains", [&] { return Query(T().contains(c["m"], Mixed(StringData("I")), false)); }, {});
    qy_run("link == key", [&] { return Query(T().links_to(c["l"], pk[2])); }, {});
    qy_run("link == ObjLink", [&] { return Query(T().links_to(c["l"], ObjLink(p->get_key(), pk[3]))); }, {});
    qy_run("link == other table", [&] { return Query(T().links_to(c["l"], ObjLink(t->get_key(), tk[0]))); }, {});
    qy_run("link mixed !=", [&] { return Query(T().not_equal(c["l"], Mixed(pk[1]))); }, {});
    qy_run("links_to list", [&] { return Query(T().links_to(c["ll"], std::vector<ObjKey>{pk[2]})); }, {});
    qy_run("not_links_to", [&] { return Query(T().not_links_to(c["l"], std::vector<ObjKey>{pk[0], pk[3]})); }, {});
    qy_run("fulltext", [&] { return Query(T().fulltext(c["ft"], "quick")); }, {});
    // Type mismatches and bad columns.
    qy_run("mismatch int str", [&] { return Query(T().equal(c["i"], StringData("x"))); }, {});
    qy_run("mismatch str int", [&] { return Query(T().equal(c["s"], int64_t(1))); }, {});
    qy_run("mismatch ts lt mixed", [&] { return Query(T().contains(c["ts"], Mixed(Timestamp(1, 1)))); }, {});
    qy_run("mismatch link int", [&] { return Query(T().equal(c["l"], int64_t(1))); }, {});
    qy_run("bad column", [&] { return Query(T().equal(ColKey(), int64_t(1))); }, {});
    qy_run("fulltext no index", [&] { return Query(T().fulltext(c["s"], "x")); }, {});
    // Query::in
    {
        std::vector<Mixed> ints = {Mixed(int64_t(1)), Mixed(int64_t(4)), Mixed(StringData("x"))};
        qy_run("in int", [&] { return Query(T().in(c["i"], ints.data(), ints.data() + ints.size())); }, {c["i"]});
        std::vector<Mixed> strs = {Mixed(StringData("gamma delta")), Mixed(StringData("Beta"))};
        qy_run("in string", [&] { return Query(T().in(c["s"], strs.data(), strs.data() + strs.size())); }, {});
        std::vector<Mixed> none;
        qy_run("in empty", [&] { return Query(T().in(c["i"], none.data(), none.data())); }, {});
        std::vector<Mixed> mx = {Mixed(int64_t(3)), Mixed(true), Mixed()};
        qy_run("in mixed", [&] { return Query(T().in(c["m"], mx.data(), mx.data() + mx.size())); }, {});
        std::vector<Mixed> oids = {Mixed(ObjectId("000000000000000000000001")), Mixed()};
        qy_run("in oid", [&] { return Query(T().in(c["oid"], oids.data(), oids.data() + oids.size())); }, {});
    }
    // Grouping, Not, Or.
    qy_run("or", [&] { return Query(T().equal(c["i"], int64_t(1)).Or().equal(c["i"], int64_t(2)).Or().equal(c["s"], StringData("beta"))); }, {c["i"]});
    qy_run("group or and", [&] { return Query(T().group().equal(c["i"], int64_t(1)).Or().equal(c["b"], true).end_group().greater(c["d"], 1.0)); }, {});
    qy_run("not", [&] { return Query(T().Not().equal(c["i"], int64_t(1))); }, {});
    qy_run("not group", [&] { return Query(T().Not().group().equal(c["i"], int64_t(1)).Or().equal(c["i"], int64_t(2)).end_group()); }, {});
    qy_run("empty group", [&] { return Query(T().group().end_group()); }, {});
    gr_try("unbalanced", [&] {
        Query q = T();
        q.end_group();
        std::printf("    validate '%s'\n", q.validate().c_str());
        Query q2 = T();
        std::printf("    validate empty '%s'\n", q2.validate().c_str());
        q2.equal(c["i"], int64_t(1));
        std::printf("    validate ok '%s'\n", q2.validate().c_str());
    });
    // Copies, moves, and_query and the operators.
    gr_try("copy move", [&] {
        Query q1 = T().equal(c["i"], int64_t(2)).Or().equal(c["i"], int64_t(3));
        Query q2(q1);
        Query q3(std::move(q2));
        Query q4;
        q4 = q3;
        Query q5;
        q5 = std::move(q4);
        q5.and_query(T().greater(c["d"], 0.5));
        Query q6 = T();
        q6.and_query(q1);
        std::printf("    %zu %zu %zu %s\n", q1.count(), q3.count(), q5.count(), q6.get_description().c_str());
    });
    // Views: TableView, LnkLst, ordering.
    gr_try("table view", [&] {
        TableView tv = T().less(c["i"], int64_t(0)).find_all();
        Query q = tv.get_parent()->where(&tv).equal(c["b"], true);
        std::printf("    %zu %lld %s\n", q.count(), (long long)q.find().value, q.get_description().c_str());
        Query qa = tv.get_parent()->where(&tv);
        std::printf("    all %zu %lld %s\n", qa.count(), (long long)qa.find().value, qa.get_description().c_str());
        std::printf("    sum %s\n", qy_opt(q.sum(c["d"])).c_str());
        TableVersions v = q.sync_view_if_needed();
        std::printf("    versions %zu\n", v.size());
        TableView tv2 = q.find_all();
        std::printf("    view all %zu\n", tv2.size());
        // A view that still lists a deleted object: for_each skips it,
        // the plain loops hand it to eval_object.
        TableView tvd = T().less(c["i"], int64_t(-3)).find_all();
        t->remove_object(tvd.get_key(1));
        Query qd = t->where(&tvd);
        Query qd2 = t->where(&tvd).equal(c["b"], true);
        std::printf("    deleted %zu %zu %zu %lld %s %s\n", tvd.size(), qd.count(), qd2.count(), (long long)qd2.find().value,
                    qy_opt(qd2.sum(c["i"])).c_str(), qy_opt(qd.max(c["d"])).c_str());
        std::printf("    deleted all %zu\n", qd2.find_all().size());
    });
    gr_try("index limits", [&] {
        for (size_t lim : {size_t(0), size_t(1), size_t(5), size_t(1000)}) {
            DescriptorOrdering lo;
            lo.append_limit(LimitDescriptor(lim));
            std::printf("    limit %zu: %zu %zu %zu\n", lim, T().equal(c["ix"], int64_t(3)).count(lo),
                        T().equal(c["ix"], int64_t(3)).greater(c["i"], int64_t(0)).count(lo),
                        T().equal(c["ix"], int64_t(3)).find_all(lo).size());
        }
    });
    gr_try("list view", [&] {
        Obj o = t->get_object(tk[0]);
        auto ll = o.get_linklist_ptr(c["ll"]);
        Query q = ll->get_target_table()->where(*ll);
        std::printf("    %zu %lld %s\n", q.count(), (long long)q.find().value, q.get_description().c_str());
        Query q2 = q;
        q2.equal(c["pn"], StringData("even"));
        std::printf("    %zu\n", q2.count());
        TableVersions v;
        q2.get_outside_versions(v);
        std::printf("    versions %zu\n", v.size());
    });
    gr_try("ordering", [&] {
        DescriptorOrdering o;
        o.append_sort(SortDescriptor({{c["d"]}}, {false}));
        o.append_limit(LimitDescriptor(4));
        Query q = T().greater(c["i"], int64_t(5));
        TableView tv = q.find_all(o);
        std::printf("    %zu %lld count %zu\n", tv.size(), (long long)tv.get_key(0).value, q.count(o));
        DescriptorOrdering lo;
        lo.append_limit(LimitDescriptor(7));
        lo.append_limit(LimitDescriptor(5));
        std::printf("    limits %zu count %zu\n", q.find_all(lo).size(), q.count(lo));
        DescriptorOrdering zero;
        zero.append_limit(LimitDescriptor(0));
        std::printf("    zero %zu count %zu\n", q.find_all(zero).size(), q.count(zero));
        DescriptorOrdering di;
        di.append_distinct(DistinctDescriptor({{c["ix"]}}));
        std::printf("    distinct count %zu\n", q.count(di));
        auto po = util::make_bind<DescriptorOrdering>();
        po->append_sort(SortDescriptor({{c["i"]}}, {true}));
        q.set_ordering(po);
        std::printf("    ordered find %lld desc %s\n", (long long)q.find().value, q.get_description().c_str());
        std::printf("    empty desc ordering %zu\n", q.find_all(DescriptorOrdering()).size());
    });
    gr_try("eval and versions", [&] {
        Query q = T().equal(c["i"], int64_t(-5)).links_to(c["l"], pk[0]);
        // eval_object needs init(): the oracle crashes without a run first.
        std::printf("    n %zu\n", q.count());
        std::printf("    eval %d %d\n", int(q.eval_object(t->get_object(tk[0]))), int(q.eval_object(t->get_object(tk[1]))));
        TableVersions v = q.sync_view_if_needed();
        std::printf("    versions %zu\n", v.size());
        std::printf("    remove %zu\n", T().equal(c["i"], int64_t(11)).remove());
        std::printf("    after %zu\n", t->size());
    });
    gr_try("asymmetric", [&] {
        Query q = a->where();
        std::printf("    %zu\n", q.count());
    });
    // Debug logging on.
    logger->set_level_threshold(util::LogCategory::query, Level::debug);
    g_qy_nohash = true;
    qy_run("log cond", [&] { return Query(T().equal(c["i"], int64_t(4)).Or().equal(c["s"], StringData("beta"))); }, {});
    qy_run("log index", [&] { return Query(T().equal(c["ix"], int64_t(2))); }, {c["i"]});
    qy_run("log all", [&] { return Query(T()); }, {});
    qy_try("log limits", [&] {
        Query q = T().greater(c["i"], int64_t(3));
        std::printf("    %zu %zu\n", q.find_all(0).size(), q.find_all(2).size());
        DescriptorOrdering lo;
        lo.append_limit(LimitDescriptor(2));
        std::printf("    %zu\n", T().count(lo));
        std::printf("    %s\n", q.get_description_safe().c_str());
    });
    logger->set_level_threshold(util::LogCategory::query, Level::off);
    g_qy_nohash = false;
    // Frozen import.
    gr_try("import", [&] {
        Query q = T().equal(c["b"], false);
        tr->commit_and_continue_as_read();
        auto frozen = tr->freeze();
        auto q2 = frozen->import_copy_of(q, PayloadPolicy::Copy);
        std::printf("    %zu %zu\n", q.count(), q2->count());
    });
    tr = nullptr;
    gr_try("stale", [&] {
        Query q = p->where();
        std::printf("    %zu\n", q.count());
    });
}

void query_checks()
{
    std::printf("query:\n");
    std::fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) {
        check(false, "query fork");
        return;
    }
    if (pid == 0) {
        if (personality(ADDR_NO_RANDOMIZE) == -1)
            _exit(126);
        setenv("RQY_CHILD", "1", 1);
        setenv("GLIBC_TUNABLES", "glibc.malloc.tcache_count=0", 1);
        execl("/proc/self/exe", "unwind_probe", static_cast<char*>(nullptr));
        _exit(127);
    }
    int st = 0;
    pid_t w;
    do {
        w = waitpid(pid, &st, 0);
    } while (w < 0 && errno == EINTR);
    check(w == pid && WIFEXITED(st) && WEXITSTATUS(st) == 0, "query child");
}

#include <realm/object-store/object_store.hpp>

// The DB logger of object_store_checks(): keeps the ObjectStore lines, with
// the DB prefix and the "<n> us" timings stripped.
struct OsRecorder : realm::util::Logger {
    std::string out;
    void do_log(const realm::util::LogCategory&, Level, const std::string& msg) override
    {
        std::string m = msg;
        if (m.rfind("DB: ", 0) == 0) {
            auto p = m.find(": ", 4);
            if (p != std::string::npos)
                m = m.substr(p + 2);
        }
        if (m.find("chema") == std::string::npos && m.find("igration") == std::string::npos)
            return;
        std::string r;
        for (size_t i = 0; i < m.size(); ++i) {
            if (std::isdigit((unsigned char)m[i])) {
                size_t j = i;
                while (j < m.size() && std::isdigit((unsigned char)m[j]))
                    ++j;
                if (m.compare(j, 3, " us") == 0) {
                    r += "N";
                    i = j - 1;
                    continue;
                }
            }
            r += m[i];
        }
        out += "      [" + r + "]\n";
    }
};

static void os_dump_group(const char* what, realm::Group& g)
{
    using namespace realm;
    std::printf("    group %s:\n", what);
    for (auto key : g.get_table_keys()) {
        auto t = g.get_table(key);
        std::string name = t->get_name();
        std::printf("      %s type %d pk %s rows %zu:", name.c_str(), int(t->get_table_type()),
                    t->get_primary_key_column() ? std::string(t->get_column_name(t->get_primary_key_column())).c_str()
                                                : "-",
                    t->size());
        for (auto col : t->get_column_keys()) {
            std::printf(" %s/%llx%s%s", std::string(t->get_column_name(col)).c_str(),
                        (unsigned long long)(col.value & 0xffffffffffffull), t->has_search_index(col) ? "/i" : "",
                        t->search_index_type(col) == IndexType::Fulltext ? "/ft" : "");
        }
        std::printf("\n");
    }
}

static int os_kind(const realm::SchemaChange& c)
{
    using namespace realm::schema_change;
    struct V {
        int operator()(AddTable) const { return 0; }
        int operator()(RemoveTable) const { return 1; }
        int operator()(ChangeTableType) const { return 2; }
        int operator()(AddInitialProperties) const { return 3; }
        int operator()(AddProperty) const { return 4; }
        int operator()(RemoveProperty) const { return 5; }
        int operator()(ChangePropertyType) const { return 6; }
        int operator()(MakePropertyNullable) const { return 7; }
        int operator()(MakePropertyRequired) const { return 8; }
        int operator()(AddIndex) const { return 9; }
        int operator()(RemoveIndex) const { return 10; }
        int operator()(ChangePrimaryKey) const { return 11; }
    };
    return c.visit(V{});
}

static void os_print_changes(const char* what, std::vector<realm::SchemaChange> const& changes)
{
    std::printf("    changes %s:", what);
    for (auto& c : changes)
        std::printf(" %d", os_kind(c));
    std::printf("\n");
}

static void os_print_schema(const char* what, realm::Schema const& s)
{
    std::printf("    schema %s:", what);
    for (auto& os : s) {
        std::printf(" %s(%u,%d){", os.name.c_str(), os.table_key.value, int(os.table_type));
        for (auto& p : os.persisted_properties)
            std::printf("%s:%d:%llx%s ", p.name.c_str(), int(p.type), (unsigned long long)(p.column_key.value & 0xffffffffffffull),
                        p.is_primary ? "*" : "");
        std::printf("}");
    }
    std::printf("\n");
}

static void object_store_checks()
{
    using namespace realm;
    std::printf("object_store:\n");
    // Names: short (SSO result), on the boundary, and long.
    for (const char* n : {"A", "Ninechars", "TenCharsXY", "AVeryLongObjectTypeNameOnTheHeap", ""}) {
        alloc_begin();
        std::string t = ObjectStore::table_name_for_object_type(n);
        alloc_end(n);
        std::printf("    name %s cap %zu\n", t.c_str(), t.capacity());
        StringData back = ObjectStore::object_type_for_table_name(t);
        std::printf("    back '%s' %d\n", std::string(back).c_str(), int(back.data() != nullptr));
    }
    for (const char* n : {"class", "class_", "metadata", "pk", "clas_x"}) {
        StringData back = ObjectStore::object_type_for_table_name(n);
        std::printf("    type of '%s': '%s' null %d\n", n, std::string(back).c_str(), int(back.data() == nullptr));
    }

    // The schema exceptions and their messages.
    {
        std::vector<ObjectSchemaValidationException> errors;
        errors.emplace_back("first error");
        errors.emplace_back("a second, much longer error message that lives on the heap");
        for (int i = 0; i < 5; ++i)
            errors.emplace_back("error number " + std::to_string(i));
        alloc_begin();
        SchemaValidationException e1(errors);
        SchemaMismatchException e2(errors);
        InvalidReadOnlySchemaChangeException e3(errors);
        InvalidAdditiveSchemaChangeException e4(errors);
        InvalidExternalSchemaChangeException e5(errors);
        InvalidSchemaVersionException e6(3, 2, false);
        InvalidSchemaVersionException e7(3, 5, true);
        alloc_end("exceptions");
        for (const Exception* e : std::initializer_list<const Exception*>{&e1, &e2, &e3, &e4, &e5, &e6, &e7})
            std::printf("    what %d: %s\n", int(e->code()), e->what());
        std::printf("    versions %llu %llu\n", (unsigned long long)e7.old_version(), (unsigned long long)e7.new_version());
        std::vector<ObjectSchemaValidationException> none;
        SchemaMismatchException e8(none);
        std::printf("    empty: %s\n", e8.what());
    }

    char tmpl[] = "/tmp/rosXXXXXX";
    std::string dir = mkdtemp(tmpl);
    auto heap = [](const char* s) {
        return std::string(s) + "_with_a_name_long_enough_for_the_heap";
    };
    auto base_schema = [&] {
        return Schema{
            {"Person",
             {{"_id", PropertyType::Int, Property::IsPrimary{true}},
              {"name", PropertyType::String},
              {"age", PropertyType::Int | PropertyType::Nullable},
              {"nick", PropertyType::String | PropertyType::Nullable, false, Property::IsIndexed{true}},
              Property("bio", Property::IsFulltextIndexed{true}),
              {"dog", PropertyType::Object | PropertyType::Nullable, "Dog"},
              {"dogs", PropertyType::Object | PropertyType::Array, "Dog"},
              {"tags", PropertyType::String | PropertyType::Set},
              {"scores", PropertyType::Int | PropertyType::Dictionary},
              {"home", PropertyType::Object | PropertyType::Nullable, "Addr"},
              {heap("score"), PropertyType::Double}}},
            {"Dog", {{"name", PropertyType::String}, {"weight", PropertyType::Double | PropertyType::Nullable}}},
            {"Addr", ObjectSchema::ObjectType::Embedded, {{"street", PropertyType::String}}},
            {heap("Long"), {{heap("prop"), PropertyType::Int}, {"d", PropertyType::Date}, {"b", PropertyType::Data}}},
            {"Uid",
             {{"_id", PropertyType::UUID, Property::IsPrimary{true}},
              {"oid", PropertyType::ObjectId},
              {"dec", PropertyType::Decimal | PropertyType::Nullable},
              {"any", PropertyType::Mixed | PropertyType::Nullable},
              {"f", PropertyType::Float},
              {"flag", PropertyType::Bool}}},
            {"Opt", {{"_id", PropertyType::String | PropertyType::Nullable, Property::IsPrimary{true}}}},
        };
    };
    // The target of the migrations: every kind of change.
    auto next_schema = [&] {
        return Schema{
            {"Person",
             {{"_id", PropertyType::Int, Property::IsPrimary{true}},
              {"name", PropertyType::String | PropertyType::Nullable},          // made optional
              {"age", PropertyType::Int},                                      // made required
              {"nick", PropertyType::String | PropertyType::Nullable},         // index removed
              {"bio", PropertyType::String, false, Property::IsIndexed{true}}, // fulltext -> general
              {"dog", PropertyType::Object | PropertyType::Nullable, "Dog"},
              {"tags", PropertyType::Int | PropertyType::Set},                 // type changed
              {"scores", PropertyType::Int | PropertyType::Dictionary},
              {"home", PropertyType::Object | PropertyType::Nullable, "Addr"},
              {heap("score"), PropertyType::Double, false, Property::IsIndexed{false}},
              {"added", PropertyType::Int},                                    // added
              {heap("added"), PropertyType::String | PropertyType::Nullable}}},
            {"Dog",
             {{"name", PropertyType::String, Property::IsPrimary{true}}, // primary key added
              {"weight", PropertyType::Double | PropertyType::Nullable}}},
            {"Addr", {{"street", PropertyType::String}}}, // embedded -> top level
            {heap("Long"), {{heap("prop"), PropertyType::Int, false, Property::IsIndexed{true}}, {"d", PropertyType::Date}, {"b", PropertyType::Data}}},
            {"Uid",
             {{"_id", PropertyType::UUID},     // primary key removed
              {"oid", PropertyType::ObjectId, Property::IsPrimary{true}},
              {"dec", PropertyType::Decimal | PropertyType::Nullable},
              {"any", PropertyType::Mixed | PropertyType::Nullable},
              {"f", PropertyType::Float},
              {"flag", PropertyType::Bool}}},
            {"New", {{"x", PropertyType::Int}}}, // table added; Opt removed
        };
    };
    int run = 0;
    auto open_db = [&](std::shared_ptr<util::Logger> logger = nullptr) {
        // apply_schema_changes() needs a DB logger: it logs through it unchecked.
        DBOptions opts;
        opts.logger = logger ? logger : std::make_shared<OsRecorder>();
        return DB::create(make_in_realm_history(), dir + "/os" + std::to_string(run++) + ".realm", opts);
    };
    auto checked = [](const char* what, auto&& f) {
        alloc_begin();
        try {
            f();
            alloc_end(what);
        }
        catch (const Exception& e) {
            alloc_end(what);
            std::printf("    %s threw %d: %s\n", what, int(e.code()), e.what());
        }
    };
    auto create = [&](Transaction& tr, Schema& s, SchemaMode mode = SchemaMode::Automatic, uint64_t version = 1) {
        Schema cur1 = ObjectStore::schema_from_group(tr);
        auto changes = cur1.compare(s, mode);
        os_print_changes("create", changes);
        checked("create", [&] {
            ObjectStore::apply_schema_changes(tr, ObjectStore::NotVersioned, s, version, mode, changes, false);
        });
    };

    // Creating the schema, and the plain accessors.
    {
        auto db = open_db();
        auto tr = db->start_write();
        std::printf("    version empty %llu, empty %d\n", (unsigned long long)ObjectStore::get_schema_version(*tr),
                    int(ObjectStore::is_empty(*tr)));
        Schema s = base_schema();
        create(*tr, s);
        os_dump_group("created", *tr);
        os_print_schema("keys", s);
        std::printf("    version %llu, empty %d\n", (unsigned long long)ObjectStore::get_schema_version(*tr),
                    int(ObjectStore::is_empty(*tr)));
        alloc_begin();
        Schema from = ObjectStore::schema_from_group(*tr);
        alloc_end("schema_from_group");
        os_print_schema("from group", from);
        alloc_begin();
        ObjectStore::set_schema_version(*tr, 7);
        ObjectStore::set_schema_keys(*tr, from);
        alloc_end("set version and keys");
        std::printf("    version %llu\n", (unsigned long long)ObjectStore::get_schema_version(*tr));
        tr->get_table("class_Dog")->create_object();
        std::printf("    empty with a dog %d\n", int(ObjectStore::is_empty(*tr)));
        tr->add_table("class___hidden")->create_object();
        tr->add_table("plain")->create_object();
        tr->get_table("class_Dog")->clear();
        std::printf("    empty with hidden and plain rows %d\n", int(ObjectStore::is_empty(*tr)));
        tr->add_table("class__")->create_object();
        std::printf("    empty with class__ row %d\n", int(ObjectStore::is_empty(*tr)));
        alloc_begin();
        auto t1 = ObjectStore::table_for_object_type(*tr, "Dog");
        auto t2 = ObjectStore::table_for_object_type(static_cast<const Group&>(*tr), heap("Long"));
        auto t3 = ObjectStore::table_for_object_type(*tr, "Missing");
        alloc_end("table_for_object_type");
        std::printf("    tables %d %d %d\n", int(bool(t1)), int(bool(t2)), int(bool(t3)));
        alloc_begin();
        ObjectStore::delete_data_for_object(*tr, "Opt");
        ObjectStore::delete_data_for_object(*tr, "Missing");
        alloc_end("delete_data_for_object");
        std::printf("    Opt left %d\n", int(bool(tr->get_table("class_Opt"))));

        // Every kind of change, explained by each verifier.
        Schema target = next_schema();
        Schema cur2 = ObjectStore::schema_from_group(*tr);
        auto changes = cur2.compare(target, SchemaMode::Automatic, true);
        os_print_changes("migrate", changes);
        std::printf("    needs_migration %d\n", int(ObjectStore::needs_migration(changes)));
        checked("no changes", [&] { ObjectStore::verify_no_changes_required(changes); });
        checked("no migration", [&] { ObjectStore::verify_no_migration_required(changes); });
        checked("additive", [&] { std::printf("    additive %d\n", int(ObjectStore::verify_valid_additive_changes(changes, true))); });
        checked("external", [&] { ObjectStore::verify_valid_external_changes(changes); });
        checked("read-only", [&] { ObjectStore::verify_compatible_for_immutable_and_readonly(changes); });
        // Subsets the verifiers accept.
        std::vector<SchemaChange> adds, idx;
        for (auto& c : changes) {
            int k = os_kind(c);
            if (k == 0 || k == 3 || k == 4)
                adds.push_back(c);
            if (k == 9 || k == 10)
                idx.push_back(c);
        }
        std::printf("    needs_migration adds %d idx %d\n", int(ObjectStore::needs_migration(adds)),
                    int(ObjectStore::needs_migration(idx)));
        checked("additive adds", [&] { std::printf("    additive %d\n", int(ObjectStore::verify_valid_additive_changes(adds, false))); });
        checked("additive idx", [&] {
            std::printf("    additive %d %d\n", int(ObjectStore::verify_valid_additive_changes(idx, false)),
                        int(ObjectStore::verify_valid_additive_changes(idx, true)));
        });
        checked("external adds", [&] { ObjectStore::verify_valid_external_changes(adds); });
        checked("no migration idx", [&] { ObjectStore::verify_no_migration_required(idx); });
        checked("read-only idx", [&] { ObjectStore::verify_compatible_for_immutable_and_readonly(idx); });
        tr->rollback();
    }

    // Read-only creation skips the tables; additive creation adds them.
    for (auto mode : {SchemaMode::ReadOnly, SchemaMode::AdditiveExplicit, SchemaMode::AdditiveDiscovered}) {
        auto db = open_db();
        auto tr = db->start_write();
        Schema s = base_schema();
        create(*tr, s, mode, 3);
        os_dump_group("mode", *tr);
        os_print_schema("mode keys", s);
        tr->commit();
    }

    // Migrations from base_schema (version 1) to next_schema.
    auto migrate = [&](const char* what, SchemaMode mode, uint64_t to, std::function<void()> fn, bool backlinks,
                       bool rows) {
        std::printf("  migrate %s:\n", what);
        auto db = open_db();
        auto tr = db->start_write();
        Schema s = base_schema();
        create(*tr, s);
        if (rows) {
            auto p = tr->get_table("class_Person");
            for (int i = 0; i < 3; ++i)
                p->create_object_with_primary_key(i).set("name", "n" + std::to_string(i)).set("age", i);
            auto d = tr->get_table("class_Dog");
            for (int i = 0; i < 2; ++i)
                d->create_object().set("name", "dog" + std::to_string(i));
        }
        Schema target = next_schema();
        Schema cur3 = ObjectStore::schema_from_group(*tr);
        auto changes = cur3.compare(target, mode);
        os_print_changes(what, changes);
        checked(what, [&] {
            ObjectStore::apply_schema_changes(*tr, 1, target, to, mode, changes, backlinks, fn);
        });
        os_dump_group(what, *tr);
        os_print_schema(what, target);
        std::printf("    version %llu\n", (unsigned long long)ObjectStore::get_schema_version(*tr));
        tr->rollback();
    };
    migrate("automatic", SchemaMode::Automatic, 2, nullptr, false, false);
    migrate("automatic rows", SchemaMode::Automatic, 2, nullptr, true, true);
    migrate("same version", SchemaMode::Automatic, 1, nullptr, false, false);
    migrate("additive", SchemaMode::AdditiveExplicit, 2, nullptr, false, false);
    migrate("manual unmigrated", SchemaMode::Manual, 2, nullptr, false, false);
    migrate("manual no function", SchemaMode::Manual, 2, std::function<void()>{}, false, false);
    {
        int calls = 0;
        migrate("with function", SchemaMode::Automatic, 2, [&] { ++calls; }, true, true);
        std::printf("    calls %d\n", calls);
    }

    // Same-version changes: only index changes apply; others are refused.
    {
        auto db = open_db();
        auto tr = db->start_write();
        Schema s = base_schema();
        create(*tr, s);
        Schema t = base_schema();
        for (auto& os : t) {
            for (auto& p : os.persisted_properties) {
                if (p.name == "nick")
                    p.is_indexed = false;
                if (p.name == "name" && os.name == "Dog")
                    p.is_indexed = true;
            }
        }
        Schema cur4 = ObjectStore::schema_from_group(*tr);
        auto changes = cur4.compare(t);
        os_print_changes("index only", changes);
        checked("index only", [&] { ObjectStore::apply_schema_changes(*tr, 1, t, 1, SchemaMode::Automatic, changes, false); });
        os_dump_group("index only", *tr);
        tr->rollback();
    }

    // Top-level to embedded: objects with two parents and with none, with
    // and without automatic backlink handling.
    for (bool backlinks : {false, true}) {
        auto db = open_db();
        auto tr = db->start_write();
        Schema s{{"Parent",
                  {{"a", PropertyType::Object | PropertyType::Nullable, "Child"},
                   {"b", PropertyType::Object | PropertyType::Nullable, "Child"}}},
                 {"Child", {{"v", PropertyType::Int}}}};
        create(*tr, s);
        auto parents = tr->get_table("class_Parent");
        auto children = tr->get_table("class_Child");
        auto shared = children->create_object().set("v", 1);
        children->create_object().set("v", 2); // no parent
        auto single = children->create_object().set("v", 3);
        parents->create_object().set("a", shared.get_key()).set("b", shared.get_key());
        parents->create_object().set("a", single.get_key());
        Schema t{{"Parent",
                  {{"a", PropertyType::Object | PropertyType::Nullable, "Child"},
                   {"b", PropertyType::Object | PropertyType::Nullable, "Child"}}},
                 {"Child", ObjectSchema::ObjectType::Embedded, {{"v", PropertyType::Int}}}};
        Schema cur = ObjectStore::schema_from_group(*tr);
        auto changes = cur.compare(t);
        os_print_changes("embed", changes);
        checked(backlinks ? "embed handled" : "embed unhandled", [&] {
            ObjectStore::apply_schema_changes(*tr, 1, t, 2, SchemaMode::Automatic, changes, backlinks, [] {});
        });
        os_dump_group("embed", *tr);
        tr->rollback();
    }

    // A migration function that renames properties (and every refusal).
    {
        auto db = open_db();
        auto tr = db->start_write();
        Schema s = base_schema();
        create(*tr, s);
        Schema target = base_schema();
        for (auto& os : target) {
            if (os.name == "Dog") {
                os.persisted_properties[0].name = "title";
                os.persisted_properties[1].name = "mass";
            }
            if (os.name == "Person")
                os.persisted_properties.erase(os.persisted_properties.begin() + 2); // age removed
        }
        // Opt is dropped from the target so "rename removed type" reaches its guard.
        {
            std::vector<ObjectSchema> kept;
            for (auto& os : target)
                if (os.name != "Opt")
                    kept.push_back(os);
            target = Schema(std::move(kept));
        }
        Schema cur5 = ObjectStore::schema_from_group(*tr);
        auto changes = cur5.compare(target);
        os_print_changes("rename", changes);
        auto try_rename = [&](const char* what, const char* type, const char* from, const char* to) {
            checked(what, [&] { ObjectStore::rename_property(*tr, target, type, from, to); });
        };
        checked("rename migration", [&] {
            ObjectStore::apply_schema_changes(*tr, 1, target, 2, SchemaMode::Automatic, changes, false, [&] {
                try_rename("rename no table", "Cat", "name", "title");
                try_rename("rename removed type", "Opt", "_id", "id");
                try_rename("rename source exists", "Person", "name", "nick");
                try_rename("rename missing old", "Dog", "nope", "title");
                try_rename("rename type change", "Dog", "name", "weight");
                try_rename("rename intermediate", "Dog", "name", "tmp_name_on_the_heap_for_sure");
                try_rename("rename to new", "Dog", "tmp_name_on_the_heap_for_sure", "title");
                try_rename("rename mass", "Dog", "weight", "mass");
            });
        });
        os_dump_group("renamed", *tr);
        os_print_schema("renamed", target);
        tr->rollback();
    }
    // rename_property's remaining checks, outside a migration.
    {
        auto db = open_db();
        auto tr = db->start_write();
        Schema s{{"R",
                  {{"a", PropertyType::Int | PropertyType::Nullable},
                   {"b", PropertyType::Int},
                   {"c", PropertyType::Int},
                   {"d", PropertyType::Int | PropertyType::Nullable},
                   {"o", PropertyType::Object | PropertyType::Nullable, "R"},
                   {"p", PropertyType::Object | PropertyType::Nullable, "S"}}},
                 {"S", {{"x", PropertyType::Int}}}};
        create(*tr, s);
        // No "o" in the target, so "other object type" reaches the type check.
        Schema target{{"R", {{"x", PropertyType::Int}, {"b", PropertyType::Int | PropertyType::Nullable}}}};
        auto rn = [&](const char* what, const char* from, const char* to) {
            checked(what, [&] { ObjectStore::rename_property(*tr, target, "R", from, to); });
        };
        rn("optional to required", "a", "b");
        rn("other object type", "o", "p");
        rn("required to optional", "c", "d");
        rn("into target prop", "c", "b");
        os_dump_group("rename checks", *tr);
        os_print_schema("rename checks", target);
        tr->rollback();
    }

    // The debug log lines (not alloc-logged: the timings vary).
    {
        auto rec = std::make_shared<OsRecorder>();
        rec->set_level_threshold(util::Logger::Level::debug);
        auto& cat = util::LogCategory::get_category("Realm");
        auto old = cat.get_default_level_threshold();
        cat.set_default_level_threshold(util::Logger::Level::debug);
        {
            auto db = open_db(rec);
            auto tr = db->start_write();
            Schema s = base_schema();
            Schema cur6 = ObjectStore::schema_from_group(*tr);
            auto changes = cur6.compare(s);
            ObjectStore::apply_schema_changes(*tr, ObjectStore::NotVersioned, s, 1, SchemaMode::Automatic, changes, false);
            Schema t = next_schema();
            Schema cur7 = ObjectStore::schema_from_group(*tr);
            changes = cur7.compare(t);
            ObjectStore::apply_schema_changes(*tr, 1, t, 4, SchemaMode::Automatic, changes, false, [] {});
            for (int m = 0; m < 8; ++m) {
                auto db2 = open_db(rec);
                auto tr2 = db2->start_write();
                Schema s2 = base_schema();
                Schema cur8 = ObjectStore::schema_from_group(*tr2);
                auto ch2 = cur8.compare(s2);
                try {
                    ObjectStore::apply_schema_changes(*tr2, m == 3 ? ObjectStore::NotVersioned : 0, s2, 9,
                                                      SchemaMode(m), ch2, false);
                }
                catch (const Exception& e) {
                    rec->out += std::string("      threw ") + e.what() + "\n";
                }
                tr2->rollback();
            }
            tr->rollback();
        }
        cat.set_default_level_threshold(old);
        std::printf("    log:\n%s", rec->out.c_str());
    }
}

#include <realm/object-store/binding_context.hpp>
#include <realm/object-store/impl/transact_log_handler.hpp>
#include <realm/object-store/impl/deep_change_checker.hpp>
#include <realm/object-store/impl/collection_change_builder.hpp>

namespace {
// A context that reports its observed rows and prints every callback.
struct TlhContext : realm::BindingContext {
    std::vector<ObserverState> rows;
    std::vector<ObserverState> get_observed_rows() override
    {
        return rows;
    }
    static void dump(const char* what, const std::vector<ObserverState>& obs, const std::vector<void*>& inv)
    {
        std::printf("      %s: %zu observers, %zu invalidated", what, obs.size(), inv.size());
        for (void* p : inv)
            std::printf(" i%zu", size_t(reinterpret_cast<uintptr_t>(p)));
        std::printf("\n");
        for (auto& o : obs) {
            std::printf("        t%u o%lld info %zu:", unsigned(o.table_key.value), (long long)o.obj_key.value,
                        size_t(reinterpret_cast<uintptr_t>(o.info)));
            for (auto& [col, ci] : o.changes) {
                std::printf(" [col %lld kind %d", (long long)(col & 0xffff), int(ci.kind));
                for (auto [b, e] : ci.indices)
                    std::printf(" %zu-%zu", b, e);
                std::printf("]");
            }
            std::printf("\n");
        }
    }
    void will_send_notifications() override
    {
        std::printf("      will_send\n");
    }
    void did_send_notifications() override
    {
        std::printf("      did_send\n");
    }
    void will_change(std::vector<ObserverState> const& o, std::vector<void*> const& inv) override
    {
        dump("will_change", o, inv);
    }
    void did_change(std::vector<ObserverState> const& o, std::vector<void*> const& inv, bool vc) override
    {
        dump(vc ? "did_change (version changed)" : "did_change", o, inv);
    }
};

void tlh_print_info(const char* what, const realm::_impl::TransactionChangeInfo& info)
{
    std::printf("    %s: schema_changed %d, %zu tables, %zu collections\n", what, int(info.schema_changed),
                info.tables.size(), info.collections.size());
    for (auto& [tk, cs] : info.tables) {
        std::printf("      t%u ins", unsigned(tk.value));
        for (auto k : cs.get_insertions())
            std::printf(" %lld", (long long)k.value);
        std::printf(" del");
        for (auto k : cs.get_deletions())
            std::printf(" %lld", (long long)k.value);
        std::printf(" mod");
        for (auto& [k, cols] : cs.get_modifications()) {
            std::printf(" %lld:", (long long)k.value);
            for (auto c : cols)
                std::printf("%lld,", (long long)(c.value & 0xffff));
        }
        std::printf("\n");
    }
    for (auto& c : info.collections)
        std::printf("      coll t%u o%lld path %zu: %s paths %zu\n", unsigned(c.table_key.value),
                    (long long)c.obj_key.value, c.path.size(), ln_changes(*c.changes).c_str(), c.changes->paths.size());
}
} // namespace

static void transact_log_handler_checks()
{
    using namespace realm;
    std::printf("transact_log_handler:\n");
    char tmpl[] = "/tmp/rtlXXXXXX";
    std::string dir = mkdtemp(tmpl);
    RealmConfig cfg;
    cfg.path = dir + "/tl.realm";
    cfg.schema = Schema{
        {"A",
         {{"id", PropertyType::Int, Property::IsPrimary{true}},
          {"v", PropertyType::Int},
          {"links", PropertyType::Object | PropertyType::Array, "B"},
          {"ints", PropertyType::Int | PropertyType::Array},
          {"strs", PropertyType::String | PropertyType::Array}}},
        {"B", {{"x", PropertyType::Int}}},
        {"C", {{"z", PropertyType::Int}, {"w", PropertyType::Int}}},
    };
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    auto report = [](const char* what, auto&& f) {
        std::printf("    %s:\n", what);
        alloc_begin();
        try {
            f();
            alloc_end(what);
            std::printf("      -> ok\n");
        }
        catch (const std::exception& e) {
            alloc_end(what);
            std::printf("      -> %s [%s]\n", util::demangle(typeid(e).name()).c_str(), e.what());
        }
    };
    {
        auto realm = Realm::get_shared_realm(cfg);
        RealmConfig cfg2 = cfg;
        cfg2.scheduler = util::Scheduler::make_dummy();
        auto writer = Realm::get_shared_realm(cfg2);
        realm->read_group(); // a read transaction to advance
        auto ctx = new TlhContext;
        realm->m_binding_context.reset(ctx);
        ctx->realm = realm;

        auto wt = [&](const char* t) {
            return writer->read_group().get_table(t);
        };
        auto write = [&](auto&& f) {
            writer->begin_transaction();
            f();
            writer->commit_transaction();
        };
        TableRef wa, wb, wc;
        ColKey cv, cl, ci, cs, cx;
        std::vector<ObjKey> bk;
        ObjKey a1, a2;
        write([&] {
            wa = wt("class_A"), wb = wt("class_B"), wc = wt("class_C");
            cv = wa->get_column_key("v"), cl = wa->get_column_key("links"), ci = wa->get_column_key("ints");
            cs = wa->get_column_key("strs"), cx = wb->get_column_key("x");
            for (int i = 0; i < 6; ++i)
                bk.push_back(wb->create_object().set(cx, i).get_key());
            a1 = wa->create_object_with_primary_key(1).get_key();
            a2 = wa->create_object_with_primary_key(2).get_key();
            auto l = wa->get_object(a1).get_linklist(cl);
            for (int i = 0; i < 4; ++i)
                l.add(bk[i]);
            auto li = wa->get_object(a1).get_list<Int>(ci);
            for (int i = 0; i < 6; ++i)
                li.add(i);
        });
        // No observers: the validating path.
        report("refresh, no observers", [&] { realm->refresh(); });
        report("refresh, nothing new", [&] { realm->refresh(); });

        auto obs = [&](TableKey t, ObjKey o, size_t info) {
            BindingContext::ObserverState s;
            s.table_key = t;
            s.obj_key = o;
            s.info = reinterpret_cast<void*>(info);
            return s;
        };
        TableKey ka = wa->get_key(), kb = wb->get_key();
        ctx->rows = {obs(ka, a1, 1), obs(ka, a2, 2), obs(kb, bk[5], 3), obs(kb, bk[4], 4)};
        write([&] {
            wa->get_object(a1).set(cv, 7);
            wb->remove_object(bk[5]);
        });
        report("refresh, set and delete", [&] { realm->refresh(); });

        // Each kind of list change KVO can express, and the ones it can't.
        write([&] { wa->get_object(a1).get_linklist(cl).insert(1, bk[0]); });
        report("list insert", [&] { realm->refresh(); });
        write([&] { wa->get_object(a1).get_linklist(cl).set(0, bk[3]); });
        report("list set", [&] { realm->refresh(); });
        write([&] { wa->get_object(a1).get_linklist(cl).remove(2); });
        report("list remove", [&] { realm->refresh(); });
        write([&] {
            auto l = wa->get_object(a1).get_linklist(cl);
            l.add(bk[1]);
            l.set(0, bk[2]);
        });
        report("list insert and set", [&] { realm->refresh(); });
        write([&] { wa->get_object(a1).get_list<Int>(ci).move(0, 4); });
        report("list move", [&] { realm->refresh(); });
        write([&] {
            auto l = wa->get_object(a1).get_list<Int>(ci);
            l.move(1, 2);
            l.move(2, 1);
        });
        report("list swap back", [&] { realm->refresh(); });
        write([&] {
            auto l = wa->get_object(a1).get_list<Int>(ci);
            l.move(5, 0);
            l.move(1, 3);
            l.set(2, 99);
        });
        report("list moves and set", [&] { realm->refresh(); });
        write([&] { wa->get_object(a1).get_list<Int>(ci).clear(); });
        report("list clear", [&] { realm->refresh(); });
        write([&] {
            auto l = wa->get_object(a1).get_linklist(cl);
            l.insert(0, bk[1]);
            l.remove(0);
        });
        report("list no-op", [&] { realm->refresh(); });
        write([&] {
            wa->get_object(a2).get_list<String>(cs).add("x");
            wa->get_object(a2).set(cv, 3);
        });
        report("other object", [&] { realm->refresh(); });
        write([&] {
            wa->get_object(a1).get_linklist(cl).add(bk[0]);
            wa->remove_object(a1);
        });
        report("observed object deleted", [&] { realm->refresh(); });

        // Begin with pending changes (promote to write with the observer).
        write([&] { wb->get_object(bk[4]).set(cx, 40); });
        report("begin, pending changes", [&] { realm->begin_transaction(); });
        report("cancel, nothing changed", [&] { realm->cancel_transaction(); });

        // Rolling back: insertions are reported as removals and new objects
        // are invalidated.
        {
            auto& g = realm->read_group();
            TableRef ra = g.get_table("class_A"), rb = g.get_table("class_B");
            realm->begin_transaction();
            ObjKey n = rb->create_object().get_key();
            ObjKey a3 = ra->create_object_with_primary_key(3).get_key();
            ctx->rows = {obs(kb, n, 5), obs(ka, a2, 6), obs(kb, bk[4], 7), obs(ka, a3, 8)};
            ra->get_object(a2).get_linklist(cl).add(n);
            ra->get_object(a2).get_linklist(cl).add(bk[4]);
            ra->get_object(a3).set(cv, 9);
            rb->get_object(bk[4]).set(cx, 41);
            report("cancel, rollback", [&] { realm->cancel_transaction(); });
        }
        ctx->rows.clear();
        realm->begin_transaction();
        realm->read_group().get_table("class_B")->create_object();
        report("cancel, no observers", [&] { realm->cancel_transaction(); });
        report("begin, no observers", [&] { realm->begin_transaction(); });
        realm->cancel_transaction();

        // Additive schema changes are allowed; removals are not.
        ctx->rows = {obs(kb, bk[4], 9)};
        write([&] { wc->add_column(type_Int, "added"); });
        report("column added", [&] { realm->refresh(); });
        write([&] { wc->remove_column(wc->get_column_key("w")); });
        report("column removed", [&] { realm->refresh(); });
        realm->m_binding_context.reset();
        realm->close();
        writer->close();
    }

    // Change info gathered directly.
    {
        auto db = DB::create(make_in_realm_history(), dir + "/direct.realm");
        TableKey kt;
        ColKey cv, cl, cm;
        std::vector<ObjKey> keys;
        {
            auto w = db->start_write();
            auto t = w->add_table("T");
            kt = t->get_key();
            cv = t->add_column(type_Int, "v");
            cl = t->add_column_list(*t, "l");
            cm = t->add_column(type_Mixed, "m", true);
            for (int i = 0; i < 5; ++i)
                keys.push_back(t->create_object().get_key());
            w->commit();
        }
        auto tr = db->start_read();
        auto pin = db->start_read();
        auto v0 = tr->get_version();
        {
            auto w = db->start_write();
            auto t = w->get_table(kt);
            t->get_object(keys[0]).set(cv, 1);
            t->get_object(keys[1]).get_linklist(cl).add(keys[2]);
            t->get_object(keys[1]).get_linklist(cl).add(keys[3]);
            t->get_object(keys[1]).get_linklist(cl).move(0, 1);
            t->get_object(keys[2]).get_linklist(cl).add(keys[0]);
            auto o3 = t->get_object(keys[3]);
            o3.set_collection(cm, CollectionType::List);
            auto ml = o3.get_list_ptr<Mixed>(cm);
            ml->insert_collection(0, CollectionType::List);
            ml->get_list(0)->add(Mixed(5));
            ml->add(Mixed(6));
            t->create_object();
            t->remove_object(keys[4]);
            t->remove_object(keys[2]);
            w->add_table("U");
            w->commit();
        }
        auto v1 = db->get_version_of_latest_snapshot();
        auto gather = [&](const char* what, bool with_tables, auto&& f) {
            _impl::TransactionChangeInfo info;
            _impl::CollectionChangeBuilder b1, b2, b3, b3b;
            if (with_tables) {
                info.tables[kt] = {};
                info.collections.push_back({kt, keys[1], StablePath{{StableIndex(cl, 0)}}, &b1});
                info.collections.push_back({kt, keys[2], StablePath{{StableIndex(cl, 0)}}, &b2});
                info.collections.push_back({kt, keys[3], StablePath{{StableIndex(cm, 0)}}, &b3});
                info.collections.push_back({kt, keys[3], StablePath{{StableIndex(cm, 0)}}, &b3b});
                info.collections.push_back({kt, keys[0], StablePath{{StableIndex(cl, 0)}}, &b1});
            }
            alloc_begin();
            f(info);
            alloc_end(what);
            tlh_print_info(what, info);
        };
        gather("parse", true, [&](auto& info) {
            auto t1 = db->start_read();
            _impl::transaction::parse(*t1, info, v0, v1);
        });
        gather("parse, nothing to gather", false, [&](auto& info) {
            auto t1 = db->start_read();
            _impl::transaction::parse(*t1, info, v0, v1);
        });
        gather("advance with info", true, [&](auto& info) {
            auto t1 = pin->duplicate();
            _impl::transaction::advance(*t1, info, VersionID{});
        });
        gather("advance with empty info", false, [&](auto& info) {
            auto t1 = pin->duplicate();
            _impl::transaction::advance(*t1, info, VersionID{});
            std::printf("    advanced to latest %d\n", int(t1->get_version() == v1));
        });
        gather("advance validated", false, [&](auto&) {
            auto t1 = pin->duplicate();
            _impl::transaction::advance(*t1, nullptr, VersionID{});
            std::printf("    advanced to latest %d\n", int(t1->get_version() == v1));
        });
        {
            auto w = db->start_write();
            w->get_table(kt)->rename_column(cv, "renamed");
            w->commit();
        }
        report("advance over a rename", [&] { _impl::transaction::advance(*tr, nullptr, VersionID{}); });
        std::printf("    stayed at %d\n", int(tr->get_version() == v0));
        report("advance backwards", [&] {
            auto t1 = db->start_read();
            _impl::transaction::advance(*t1, nullptr, VersionID{v0, 0});
        });
        _impl::UnsupportedSchemaChange e;
        std::printf("    %s\n", e.what());
    }
}

// object-store/shared_realm.cpp: Realm lifecycle, schema updates and
// migrations, synchronous writes, the async write queue, notify/refresh,
// convert/delete_files and key path resolution.
namespace {
struct SrQueueScheduler final : realm::util::Scheduler {
    std::vector<realm::util::UniqueFunction<void()>> q;
    void invoke(realm::util::UniqueFunction<void()>&& f) override
    {
        q.push_back(std::move(f));
    }
    bool is_on_thread() const noexcept override
    {
        return true;
    }
    bool is_same_as(const Scheduler* other) const noexcept override
    {
        return other == this;
    }
    bool can_invoke() const noexcept override
    {
        return true;
    }
};
struct SrContext : realm::BindingContext {
    void before_notify() override
    {
        std::printf("      ctx before_notify\n");
    }
    void changes_available() override
    {
        std::printf("      ctx changes_available\n");
    }
    void did_change(std::vector<ObserverState> const& o, std::vector<void*> const& i, bool v) override
    {
        std::printf("      ctx did_change %zu %zu %d\n", o.size(), i.size(), int(v));
    }
    void schema_did_change(realm::Schema const& s) override
    {
        std::printf("      ctx schema_did_change %zu\n", s.size());
    }
};
struct SrBeginCtx : realm::BindingContext {
    realm::Realm* r = nullptr;
    void before_notify() override
    {
        std::printf("      ctx2 before_notify, begins a write\n");
        r->begin_transaction();
    }
    void changes_available() override
    {
        std::printf("      ctx2 changes_available\n");
    }
};
} // namespace

static void shared_realm_checks()
{
    using namespace realm;
    std::printf("shared_realm:\n");
    char tmpl[] = "/tmp/rsrXXXXXX";
    std::string dir = mkdtemp(tmpl);
    auto report = [](const char* what, auto&& f) {
        std::printf("    %s:\n", what);
        alloc_begin();
        try {
            f();
            alloc_end(what);
            std::printf("      -> ok\n");
        }
        catch (const std::exception& e) {
            alloc_end(what);
            std::printf("      -> %s [%s]\n", util::demangle(typeid(e).name()).c_str(), e.what());
        }
    };
    auto dump_kpa = [](const KeyPathArray& kpa) {
        std::printf("      kpa %zu:", kpa.size());
        for (auto& kp : kpa) {
            std::printf(" [");
            for (auto& [t, c] : kp)
                std::printf(" %u:%llx", unsigned(t.value), (unsigned long long)c.value);
            std::printf(" ]");
        }
        std::printf("\n");
    };
    Schema schema{
        {"A",
         {{"id", PropertyType::Int, Property::IsPrimary{true}},
          {"v", PropertyType::Int},
          {"b", PropertyType::Object | PropertyType::Nullable, "B"},
          {"bs", PropertyType::Object | PropertyType::Array, "B"},
          {"s", PropertyType::String}}},
        {"B",
         {{"x", PropertyType::Int},
          {"c", PropertyType::Object | PropertyType::Nullable, "C"}},
         {{"owners", PropertyType::LinkingObjects | PropertyType::Array, "A", "bs"}}},
        {"C", {{"z", PropertyType::Int}}},
    };
    RealmConfig cfg;
    cfg.path = dir + "/sr.realm";
    cfg.schema_version = 1;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();

    SharedRealm realm;
    report("open", [&] {
        realm = Realm::get_shared_realm(cfg);
        std::printf("      empty %d version %llu\n", int(realm->is_empty()),
                    (unsigned long long)realm->schema_version());
    });
    report("update_schema", [&] {
        realm->update_schema(schema, 1);
        std::printf("      classes %zu\n", realm->schema().size());
    });
    report("update_schema same", [&] { realm->update_schema(schema, 1); });
    report("update_schema lower", [&] { realm->update_schema(schema, 0); });
    {
        RealmConfig c2 = cfg;
        c2.scheduler = util::Scheduler::make_dummy();
        c2.schema = schema;
        c2.schema_version = 1;
        report("second realm", [&] {
            auto r2 = Realm::get_shared_realm(c2);
            std::printf("      versions %llu\n", (unsigned long long)r2->get_number_of_versions());
            r2->close();
        });
    }
    auto ctx = new SrContext;
    realm->m_binding_context.reset(ctx);
    // Synchronous writes and their errors.
    report("commit without write", [&] { realm->commit_transaction(); });
    report("cancel without write", [&] { realm->cancel_transaction(); });
    report("begin", [&] { realm->begin_transaction(); });
    report("begin twice", [&] { realm->begin_transaction(); });
    report("refresh in write", [&] { std::printf("      %d\n", int(realm->refresh())); });
    report("write objects", [&] {
        auto& g = realm->read_group();
        auto a = g.get_table("class_A"), b = g.get_table("class_B"), c = g.get_table("class_C");
        auto co = c->create_object().set("z", 5);
        auto bo = b->create_object().set("x", 1).set("c", co.get_key());
        auto ao = a->create_object_with_primary_key(1).set("v", 2).set("b", bo.get_key());
        ao.get_linklist("bs").add(bo.get_key());
    });
    report("commit", [&] { realm->commit_transaction(); });
    report("begin+cancel", [&] {
        realm->begin_transaction();
        realm->read_group().get_table("class_C")->create_object();
        realm->cancel_transaction();
    });
    report("versions", [&] {
        auto v = realm->read_transaction_version();
        auto cv = realm->current_transaction_version();
        auto ls = realm->latest_snapshot_version();
        std::printf("      %llu %d %d %llu\n", (unsigned long long)v.version, int(bool(cv)), int(bool(ls)),
                    (unsigned long long)realm->get_number_of_versions());
    });
    report("classes", [&] {
        auto cls = realm->get_classes();
        auto cb = realm->get_class("B");
        std::printf("      %zu\n", cls.size());
    });
    report("class missing", [&] { realm->get_class("Nope"); });
    report("pending async", [&] {
        std::printf("      %d %d\n", int(realm->has_pending_async_work()), int(realm->is_in_async_transaction()));
    });

    // Key paths.
    auto ka = realm->schema().find("A")->table_key;
    auto kp = [&](const char* what, std::vector<std::string> paths) {
        report(what, [&] { dump_kpa(realm->create_key_path_array("A", paths)); });
    };
    kp("kp v", {"v"});
    kp("kp b.x", {"b.x"});
    kp("kp star", {"*"});
    kp("kp b.*", {"b.*"});
    kp("kp *.*", {"*.*"});
    kp("kp *.*.*", {"*.*.*"});
    kp("kp bs.owners.v", {"bs.owners.v"});
    kp("kp several", {"v", "s", "bs.x", "b.c.z"});
    kp("kp bad", {"nope"});
    kp("kp not a link", {"v.x"});
    kp("kp star then bad", {"*.nope"});
    kp("kp *.x", {"*.x"});
    kp("kp none", {});
    report("kp table key", [&] {
        const char* p[] = {"b.c", "*"};
        dump_kpa(realm->create_key_path_array(ka, 2, p));
    });

    // The async write queue (no write mutex is requested while a write is open).
    {
        RealmConfig c3 = cfg;
        auto qs = std::make_shared<SrQueueScheduler>();
        c3.scheduler = qs;
        auto r3 = Realm::get_shared_realm(c3);
        report("async begin, dummy scheduler", [&] { realm->async_begin_transaction([] {}); });
        report("async commit, no write", [&] { r3->async_commit_transaction(); });
        r3->begin_transaction();
        std::vector<Realm::AsyncHandle> hs;
        report("async begin x40", [&] {
            for (int i = 0; i < 40; ++i)
                hs.push_back(r3->async_begin_transaction([] {}, i % 3 == 0));
            std::printf("      pending %d\n", int(r3->has_pending_async_work()));
        });
        report("async cancel middle", [&] {
            std::printf("      %d %d %d\n", int(r3->async_cancel_transaction(hs[3])),
                        int(r3->async_cancel_transaction(hs[30])), int(r3->async_cancel_transaction(hs[3])));
        });
        report("async cancel rest", [&] {
            for (size_t i = 0; i < hs.size(); ++i)
                if (i != 3 && i != 30)
                    r3->async_cancel_transaction(hs[i]);
            std::printf("      pending %d\n", int(r3->has_pending_async_work()));
        });
        report("async cancel unknown", [&] { std::printf("      %d\n", int(r3->async_cancel_transaction(999))); });
        report("cancel, empty queue", [&] { r3->cancel_transaction(); });
        std::printf("    queued %zu\n", qs->q.size());
        qs->q.clear();
        report("invalidate", [&] { r3->invalidate(); });
        report("close", [&] { r3->close(); });
        report("closed begin", [&] { r3->begin_transaction(); });
        report("closed async cancel", [&] { r3->async_cancel_transaction(0); });
    }

    // notify / refresh against another writer.
    {
        RealmConfig c4 = cfg;
        c4.scheduler = util::Scheduler::make_dummy();
        auto w = Realm::get_shared_realm(c4);
        auto commit_one = [&] {
            w->begin_transaction();
            w->read_group().get_table("class_C")->create_object().set("z", 9);
            w->commit_transaction();
        };
        commit_one();
        report("notify", [&] { realm->notify(); });
        commit_one();
        report("refresh", [&] { std::printf("      %d\n", int(realm->refresh())); });
        report("refresh again", [&] { std::printf("      %d\n", int(realm->refresh())); });
        realm->set_auto_refresh(false);
        commit_one();
        report("notify, no auto refresh", [&] { realm->notify(); });
        realm->set_auto_refresh(true);
        report("invalidate realm", [&] { realm->invalidate(); });
        commit_one();
        report("notify, no read tr", [&] { realm->notify(); });
        report("refresh, no read tr", [&] {
            realm->invalidate();
            std::printf("      %d\n", int(realm->refresh()));
        });
        commit_one();
        {
            auto c2 = new SrBeginCtx;
            c2->r = realm.get();
            realm->m_binding_context.reset(c2);
            report("notify, write begun in before_notify", [&] {
                realm->notify();
                std::printf("      in write %d\n", int(realm->is_in_transaction()));
            });
            realm->cancel_transaction();
            realm->m_binding_context.reset(new SrContext);
        }
        w->close();
    }

    // Schema: additive, subsets, migrations.
    {
        std::vector<ObjectSchema> mv(schema.begin(), schema.end());
        mv.push_back({"D", {{"d", PropertyType::Int}}});
        Schema more(std::move(mv));
        report("update_schema add class", [&] { realm->update_schema(more, 1); });
        report("set_schema_subset", [&] { realm->set_schema_subset(schema); });
        report("rename_property outside migration", [&] {
            realm->begin_transaction();
            Schema s = realm->schema();
            realm->rename_property(s, "C", "z", "zz");
        });
        if (realm->is_in_transaction())
            realm->cancel_transaction();
        Schema changed{
            {"A",
             {{"id", PropertyType::Int, Property::IsPrimary{true}},
              {"v", PropertyType::Int},
              {"b", PropertyType::Object | PropertyType::Nullable, "B"},
              {"bs", PropertyType::Object | PropertyType::Array, "B"},
              {"s", PropertyType::String}}},
            {"B",
             {{"x", PropertyType::Int},
              {"c", PropertyType::Object | PropertyType::Nullable, "C"}},
             {{"owners", PropertyType::LinkingObjects | PropertyType::Array, "A", "bs"}}},
            {"C", {{"zz", PropertyType::Int}}},
        };
        report("migration needed, no bump", [&] { realm->update_schema(changed, 1); });
        report("migration", [&] {
            realm->update_schema(changed, 2, [](SharedRealm old_r, SharedRealm new_r, Schema& s) {
                std::printf("      migrating %llu -> %llu, %zu classes\n",
                            (unsigned long long)old_r->schema_version(), (unsigned long long)new_r->schema_version(),
                            s.size());
                new_r->rename_property(s, "C", "z", "zz");
            });
            std::printf("      version %llu\n", (unsigned long long)realm->schema_version());
        });
        report("migration throws", [&] {
            std::vector<ObjectSchema> cv(changed.begin(), changed.end());
            cv.push_back({"E", {{"e", PropertyType::Int}}});
            Schema c2(std::move(cv));
            realm->update_schema(c2, 3, [](SharedRealm, SharedRealm, Schema&) {
                throw std::runtime_error("boom");
            });
        });
        report("version after throw", [&] {
            std::printf("      version %llu in write %d\n", (unsigned long long)realm->schema_version(),
                        int(realm->is_in_transaction()));
        });
    }
    report("schema version of file", [&] {
        std::printf("      %llu\n", (unsigned long long)Realm::get_schema_version(cfg));
    });

    // write_copy / convert / compact / freeze.
    report("write_copy", [&] { std::printf("      %zu\n", realm->write_copy().size()); });
    report("convert", [&] {
        RealmConfig c5;
        c5.path = dir + "/converted.realm";
        realm->convert(c5, false);
    });
    report("convert merge", [&] {
        RealmConfig c5;
        c5.path = dir + "/converted.realm";
        c5.automatic_change_notifications = false;
        c5.scheduler = util::Scheduler::make_dummy();
        realm->convert(c5, true);
    });
    report("convert bad key", [&] {
        RealmConfig c5;
        c5.path = dir + "/converted2.realm";
        c5.encryption_key = std::vector<char>(10, 'k');
        realm->convert(c5, false);
    });
    report("freeze", [&] {
        auto f = realm->freeze();
        std::printf("      frozen %d refresh %d\n", int(f->is_frozen()), int(f->refresh()));
        f->notify();
        f->close();
    });
    // compact() logs a line carrying the pid: keep it out of the alloc log.
    std::printf("    compact in use: %d\n", int(realm->compact()));
    report("delete open", [&] {
        try {
            Realm::delete_files(cfg.path);
        }
        catch (const FileAccessError& e) {
            std::string m = e.what();
            m.replace(m.find(dir), dir.size(), "DIR");
            std::printf("      caught %s [%s]\n", util::demangle(typeid(e).name()).c_str(), m.c_str());
        }
    });
    realm->m_binding_context.reset();
    report("close realm", [&] { realm->close(); });
    report("verify closed", [&] { realm->verify_open(); });
    realm.reset();
    report("delete files", [&] {
        bool d = false;
        Realm::delete_files(dir + "/converted.realm", &d);
        std::printf("      %d\n", int(d));
    });
    report("delete missing dir", [&] {
        bool d = true;
        Realm::delete_files(dir + "/nodir/x.realm", &d);
        std::printf("      %d\n", int(d));
    });
}

#include <realm/object-store/thread_safe_reference.hpp>

static void realm_coordinator_checks()
{
    using namespace realm;
    using _impl::RealmCoordinator;
    std::printf("realm_coordinator:\n");
    char tmpl[] = "/tmp/rrcXXXXXX";
    std::string dir = mkdtemp(tmpl);
    auto report = [&](const char* what, auto&& f) {
        std::printf("    %s:\n", what);
        alloc_begin();
        try {
            f();
            alloc_end(what);
            std::printf("      -> ok\n");
        }
        catch (const std::exception& e) {
            alloc_end(what);
            std::string msg = e.what();
            for (size_t p; (p = msg.find(dir)) != std::string::npos;)
                msg.replace(p, dir.size(), "<dir>");
            std::printf("      -> %s [%s]\n", util::demangle(typeid(e).name()).c_str(), msg.c_str());
        }
    };
    Schema schema{
        {"A", {{"id", PropertyType::Int, Property::IsPrimary{true}}, {"v", PropertyType::Int}}},
    };
    Schema schema2{
        {"A", {{"id", PropertyType::Int, Property::IsPrimary{true}}, {"v", PropertyType::Int}, {"w", PropertyType::Int}}},
    };
    auto base = [&](const char* name) {
        RealmConfig c;
        c.path = dir + "/" + name;
        c.schema_version = 1;
        c.automatic_change_notifications = false;
        c.scheduler = util::Scheduler::make_dummy();
        return c;
    };

    // set_config's argument checks, in source order.
    auto bad = [&](const char* what, auto&& edit) {
        report(what, [&] {
            RealmConfig c = base("bad.realm");
            edit(c);
            Realm::get_shared_realm(c);
        });
    };
    bad("key 10 bytes", [](RealmConfig& c) { c.encryption_key.assign(10, 'k'); });
    bad("additive + migration", [](RealmConfig& c) {
        c.schema_mode = SchemaMode::AdditiveExplicit;
        c.migration_function = [](SharedRealm, SharedRealm, Schema&) {};
    });
    bad("additive discovered + migration", [](RealmConfig& c) {
        c.schema_mode = SchemaMode::AdditiveDiscovered;
        c.migration_function = [](SharedRealm, SharedRealm, Schema&) {};
    });
    bad("immutable + migration", [](RealmConfig& c) {
        c.schema_mode = SchemaMode::Immutable;
        c.migration_function = [](SharedRealm, SharedRealm, Schema&) {};
    });
    bad("readonly + migration", [](RealmConfig& c) {
        c.schema_mode = SchemaMode::ReadOnly;
        c.migration_function = [](SharedRealm, SharedRealm, Schema&) {};
    });
    bad("immutable + init", [](RealmConfig& c) {
        c.schema_mode = SchemaMode::Immutable;
        c.initialization_function = [](SharedRealm) {};
    });
    bad("readonly + init", [](RealmConfig& c) {
        c.schema_mode = SchemaMode::ReadOnly;
        c.initialization_function = [](SharedRealm) {};
    });
    bad("schema without version", [&](RealmConfig& c) {
        c.schema = schema;
        c.schema_version = ObjectStore::NotVersioned;
    });
    static const char buf[16] = {};
    bad("buffer not immutable", [](RealmConfig& c) { c.realm_data = BinaryData(buf, 16); });
    bad("buffer not in memory", [](RealmConfig& c) {
        c.realm_data = BinaryData(buf, 16);
        c.schema_mode = SchemaMode::Immutable;
    });
    bad("buffer and path", [](RealmConfig& c) {
        c.realm_data = BinaryData(buf, 16);
        c.schema_mode = SchemaMode::Immutable;
        c.in_memory = true;
    });
    bad("buffer and key", [](RealmConfig& c) {
        c.realm_data = BinaryData(buf, 16);
        c.schema_mode = SchemaMode::Immutable;
        c.in_memory = true;
        c.path.clear();
        c.encryption_key.assign(64, 'k');
    });
    bad("in memory with key", [](RealmConfig& c) {
        c.in_memory = true;
        c.encryption_key.assign(64, 'k');
    });
    bad("immutable missing file", [](RealmConfig& c) { c.schema_mode = SchemaMode::Immutable; });
    bad("garbage buffer", [](RealmConfig& c) {
        c.realm_data = BinaryData(buf, 16);
        c.schema_mode = SchemaMode::Immutable;
        c.in_memory = true;
        c.path.clear();
    });

    // A Realm that stays open, so the mismatch checks apply.
    RealmConfig cfg = base("rc.realm");
    cfg.schema = schema;
    SharedRealm realm;
    report("open", [&] {
        realm = Realm::get_shared_realm(cfg);
        std::printf("      classes %zu version %llu\n", realm->schema().size(),
                    (unsigned long long)realm->schema_version());
    });
    auto mismatch = [&](const char* what, auto&& edit) {
        report(what, [&] {
            RealmConfig c = cfg;
            edit(c);
            Realm::get_shared_realm(c);
        });
    };
    mismatch("mismatch read permissions", [](RealmConfig& c) {
        c.schema_mode = SchemaMode::Immutable;
        c.schema = util::none;
    });
    mismatch("mismatch in memory", [](RealmConfig& c) { c.in_memory = true; });
    mismatch("mismatch key", [](RealmConfig& c) { c.encryption_key.assign(64, 'k'); });
    mismatch("mismatch schema mode", [](RealmConfig& c) { c.schema_mode = SchemaMode::AdditiveExplicit; });
    mismatch("mismatch schema version", [](RealmConfig& c) { c.schema_version = 7; });
    mismatch("cached, other schema", [&](RealmConfig& c) {
        c.schema = schema2;
        c.scheduler = realm->scheduler();
        c.cache = true;
    });
    report("same config, other scheduler", [&] {
        RealmConfig c = cfg;
        c.scheduler = util::Scheduler::make_dummy();
        auto r2 = Realm::get_shared_realm(c);
        std::printf("      same %d\n", int(r2 == realm));
    });
    report("cached same scheduler", [&] {
        RealmConfig c = cfg;
        c.cache = true;
        c.scheduler = realm->scheduler();
        auto r2 = Realm::get_shared_realm(c);
        auto r3 = Realm::get_shared_realm(c);
        std::printf("      same %d\n", int(r2 == r3));
    });

    auto coord = RealmCoordinator::get_coordinator(cfg.path);
    report("existing coordinator", [&] {
        auto c = RealmCoordinator::get_existing_coordinator(cfg.path);
        auto none = RealmCoordinator::get_existing_coordinator(dir + "/none.realm");
        std::printf("      %d %d %d\n", int(c == coord), int(bool(none)), int(c->get_path() == cfg.path));
    });
    report("schema cache", [&] {
        Schema s;
        uint64_t v = 0, tv = 0;
        bool got = coord->get_cached_schema(s, v, tv);
        std::printf("      %d %zu %llu %llu %llu\n", int(got), s.size(), (unsigned long long)v,
                    (unsigned long long)tv, (unsigned long long)coord->get_schema_version());
        coord->advance_schema_cache(tv, tv + 5);
        coord->get_cached_schema(s, v, tv);
        std::printf("      advanced %llu\n", (unsigned long long)tv);
        coord->advance_schema_cache(0, 1);
        // previous above max (unchecked in release): min must stay put, so
        // a later advance from below still raises max.
        coord->advance_schema_cache(tv + 10, tv + 1);
        coord->advance_schema_cache(tv, tv + 5);
        coord->get_cached_schema(s, v, tv);
        std::printf("      advanced %llu\n", (unsigned long long)tv);
        coord->cache_schema(schema2, 9, tv - 1);
        coord->cache_schema(Schema{}, 9, tv + 1);
        coord->cache_schema(schema2, ObjectStore::NotVersioned, tv + 1);
        coord->get_cached_schema(s, v, tv);
        std::printf("      %zu %llu %llu\n", s.size(), (unsigned long long)v, (unsigned long long)tv);
        coord->cache_schema(schema2, 3, tv + 1);
        coord->get_cached_schema(s, v, tv);
        std::printf("      %zu %llu %llu\n", s.size(), (unsigned long long)v, (unsigned long long)tv);
        coord->clear_schema_cache_and_set_schema_version(1);
        std::printf("      cleared %d %llu\n", int(coord->get_cached_schema(s, v, tv)),
                    (unsigned long long)coord->get_schema_version());
    });
    report("write", [&] {
        realm->begin_transaction();
        realm->read_group().get_table("class_A")->create_object_with_primary_key(1).set("v", 2);
        realm->commit_transaction();
        std::printf("      can_advance %d versions %llu\n", int(coord->can_advance(*realm)),
                    (unsigned long long)coord->get_number_of_versions());
    });
    report("freeze", [&] {
        auto f = realm->freeze();
        auto f2 = coord->freeze_realm(*realm);
        std::printf("      frozen %d %d same %d\n", int(f->is_frozen()), int(f2->is_frozen()), int(f == f2));
    });
    report("frozen at version", [&] {
        RealmConfig c = cfg;
        c.scheduler = nullptr;
        auto f = coord->get_realm(c, realm->read_transaction_version());
        std::printf("      frozen %d\n", int(f->is_frozen()));
    });
    report("unbound realm", [&] {
        auto ref = coord->get_unbound_realm();
        auto r = Realm::get_shared_realm(std::move(ref), util::Scheduler::make_dummy());
        std::printf("      %d\n", int(bool(r)));
    });
    report("get_realm(scheduler)", [&] {
        auto r = coord->get_realm(util::Scheduler::make_dummy());
        // get_realm() with no scheduler uses make_default(), which has no
        // event loop on Linux and terminates; only the explicit form here.
        auto r2 = coord->get_realm(r->scheduler(), true);
        std::printf("      %d %d\n", int(bool(r)), int(r2 == r));
    });
    report("begin_read", [&] {
        auto t = coord->begin_read();
        auto t2 = coord->begin_read(realm->read_transaction_version(), true);
        std::printf("      %llu %d\n", (unsigned long long)t->get_version(), int(t2->is_frozen()));
    });
    report("compact busy", [&] { std::printf("      %d\n", int(coord->compact())); });
    report("get_cached_realm", [&] {
        RealmConfig c = cfg;
        auto none = coord->get_cached_realm(c);
        c.cache = true;
        auto r = coord->get_cached_realm(c, realm->scheduler());
        std::printf("      %d %d\n", int(bool(none)), int(bool(r)));
    });

    // Notifiers.
    report("notifier", [&] {
        Results res(realm, realm->read_group().get_table("class_A"));
        int calls = 0;
        size_t ins = 0;
        auto token = res.add_notification_callback([&](CollectionChangeSet c) {
            ++calls;
            ins += c.insertions.count();
        });
        coord->on_change();
        realm->notify();
        realm->begin_transaction();
        realm->read_group().get_table("class_A")->create_object_with_primary_key(2);
        realm->commit_transaction();
        coord->on_change();
        realm->notify();
        realm->refresh();
        std::printf("      calls %d ins %zu\n", calls, ins);
        auto t2 = res.add_notification_callback([](CollectionChangeSet) {});
        coord->on_change();
        realm->begin_transaction();
        realm->read_group().get_table("class_A")->create_object_with_primary_key(3);
        realm->commit_transaction();
        coord->on_change();
        realm->notify();
        std::printf("      calls %d ins %zu\n", calls, ins);
    });
    report("remote write", [&] {
        RealmConfig c = cfg;
        c.scheduler = util::Scheduler::make_dummy();
        auto other = Realm::get_shared_realm(c);
        Results res(realm, realm->read_group().get_table("class_A"));
        int calls = 0;
        size_t ins = 0;
        auto token = res.add_notification_callback([&](CollectionChangeSet ch) {
            ++calls;
            ins += ch.insertions.count();
        });
        coord->on_change();
        realm->notify();
        for (int k = 10; k < 13; ++k) {
            other->begin_transaction();
            other->read_group().get_table("class_A")->create_object_with_primary_key(k);
            other->commit_transaction();
            coord->on_change();
            auto before = realm->read_transaction_version().version;
            realm->notify();
            std::printf("      %d: advanced %d calls %d ins %zu\n", k,
                        int(realm->read_transaction_version().version > before), calls, ins);
        }
        // A write before the notifier has run, then a notify.
        other->begin_transaction();
        other->read_group().get_table("class_A")->create_object_with_primary_key(20);
        other->commit_transaction();
        auto before = realm->read_transaction_version().version;
        realm->notify();
        std::printf("      not run: advanced %d calls %d\n",
                    int(realm->read_transaction_version().version > before), calls);
        coord->on_change();
        realm->notify();
        std::printf("      after run: calls %d ins %zu\n", calls, ins);
    });
    report("notifier dies after commit", [&] {
        {
            Results res(realm, realm->read_group().get_table("class_A"));
            auto token = res.add_notification_callback([](CollectionChangeSet) {});
            coord->on_change();
            realm->notify();
            realm->begin_transaction();
            realm->read_group().get_table("class_A")->create_object_with_primary_key(30);
            realm->commit_transaction();
        }
        coord->on_change();
        Results res(realm, realm->read_group().get_table("class_A"));
        size_t ins = 0, mods = 0;
        int calls = 0;
        auto token = res.add_notification_callback([&](CollectionChangeSet ch) {
            ++calls;
            ins += ch.insertions.count();
            mods += ch.modifications.count();
        });
        coord->on_change();
        realm->notify();
        realm->begin_transaction();
        realm->read_group().get_table("class_A")->create_object_with_primary_key(31);
        realm->commit_transaction();
        coord->on_change();
        realm->notify();
        std::printf("      calls %d ins %zu mods %zu size %zu\n", calls, ins, mods, res.size());
    });
    report("advance after notifier gone", [&] {
        coord->on_change();
        realm->refresh();
    });

    // A second path: compaction on launch, delete_and_reopen.
    // compact() logs "DB compacted ... in N us": the timing changes the
    // message length, so keep info messages unformatted for this case.
    auto level = util::Logger::get_default_logger()->get_level_threshold();
    util::Logger::get_default_logger()->set_level_threshold(util::Logger::Level::warn);
    // The file is created, closed and the coordinator torn down outside the
    // alloc log: tearing down the last coordinator races its helper threads'
    // frees against the main thread's (seen as swapped -29/-64 frees). The
    // reopened Realm is likewise released after the log ends.
    std::shared_ptr<Realm> compacted;
    {
        RealmConfig c = base("compact.realm");
        c.schema = schema;
        auto r = Realm::get_shared_realm(c);
        r->close();
    }
    RealmCoordinator::clear_cache();
    report("compact on launch", [&] {
        RealmConfig c = base("compact.realm");
        c.schema = schema;
        int asked = 0;
        c.should_compact_on_launch_function = [&](uint64_t total, uint64_t used) {
            ++asked;
            return total > used;
        };
        compacted = Realm::get_shared_realm(c);
        std::printf("      asked %d\n", asked);
    });
    compacted.reset();
    util::Logger::get_default_logger()->set_level_threshold(level);
    report("reset file mode", [&] {
        RealmConfig c = base("reset.realm");
        c.schema = schema;
        c.schema_mode = SchemaMode::SoftResetFile;
        auto r = Realm::get_shared_realm(c);
        std::printf("      %zu\n", r->schema().size());
    });
    report("clear_all_caches", [&] {
        RealmConfig c = base("clear.realm");
        auto r = Realm::get_shared_realm(c);
        RealmCoordinator::clear_all_caches();
        std::printf("      closed %d\n", int(r->is_closed()));
    });
    coord.reset();
    realm->close();
    realm.reset();
    report("clear_cache", [&] { RealmCoordinator::clear_cache(); });
    report("assert_no_open_realms", [&] { RealmCoordinator::assert_no_open_realms(); });
}

static void results_checks()
{
    using namespace realm;
    std::printf("results:\n");
    char tmpl[] = "/tmp/rrsXXXXXX";
    std::string dir = mkdtemp(tmpl);
    auto report = [](const char* what, auto&& f) {
        std::printf("    %s:\n", what);
        alloc_begin();
        try {
            f();
            alloc_end(what);
            std::printf("      -> ok\n");
        }
        catch (const std::exception& e) {
            alloc_end(what);
            std::printf("      -> %s [%s]\n", util::demangle(typeid(e).name()).c_str(), e.what());
        }
    };
    auto omix = [](const util::Optional<Mixed>& m) {
        return m ? m->to_string(100) : std::string("none");
    };
    auto keys_of = [](Results& r) {
        std::string o;
        for (size_t i = 0; i < r.size(); ++i)
            o += r.get_any(i).to_string(100) + " ";
        return o;
    };
    auto ids_of = [](Results& r) {
        std::string o;
        for (size_t i = 0; i < r.size(); ++i)
            o += std::to_string(r.get<Obj>(i).get<Int>("id")) + " ";
        return o;
    };
    Schema schema{
        {"P",
         {{"id", PropertyType::Int, Property::IsPrimary{true}},
          {"n", PropertyType::Int},
          {"d", PropertyType::Double},
          {"s", PropertyType::String},
          {"t", PropertyType::Date | PropertyType::Nullable},
          {"q", PropertyType::Object | PropertyType::Nullable, "Q"},
          {"qs", PropertyType::Object | PropertyType::Array, "Q"},
          {"ints", PropertyType::Int | PropertyType::Array},
          {"strs", PropertyType::String | PropertyType::Array | PropertyType::Nullable},
          {"dict", PropertyType::Int | PropertyType::Dictionary},
          {"mix", PropertyType::Mixed | PropertyType::Nullable},
          {"ml", PropertyType::Mixed | PropertyType::Array | PropertyType::Nullable},
          {"md", PropertyType::Mixed | PropertyType::Dictionary | PropertyType::Nullable}}},
        {"Q",
         {{"x", PropertyType::Int}, {"name", PropertyType::String}},
         {{"ps", PropertyType::LinkingObjects | PropertyType::Array, "P", "qs"}}},
    };
    RealmConfig cfg;
    cfg.path = dir + "/rs.realm";
    cfg.schema_version = 1;
    cfg.schema = schema;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    SharedRealm realm = Realm::get_shared_realm(cfg);
    RealmConfig cfg2 = cfg;
    cfg2.scheduler = util::Scheduler::make_dummy();
    SharedRealm keep = Realm::get_shared_realm(cfg2);
    auto& g = realm->read_group();
    auto tp = g.get_table("class_P");
    auto tq = g.get_table("class_Q");
    ColKey cn = tp->get_column_key("n"), cd = tp->get_column_key("d"), cs = tp->get_column_key("s");

    // An unbacked Results.
    {
        Results r;
        report("empty", [&] {
            std::printf("      size %zu mode %d valid %d type %d frozen %d order %d\n", r.size(),
                        int(r.get_mode()), int(r.is_valid()), int(r.get_type()), int(r.is_frozen()),
                        int(r.is_in_table_order()));
            std::printf("      first %d any_max %s\n", int(bool(r.first<Obj>())), omix(r.max()).c_str());
        });
        report("empty get", [&] { (void)r.get<Obj>(0); });
        report("empty clear", [&] { r.clear(); });
        report("empty snap", [&] { std::printf("      %zu\n", r.snapshot().size()); });
    }

    report("rs write", [&] {
        realm->begin_transaction();
        Obj q1 = tq->create_object().set("x", 3).set("name", "c");
        Obj q2 = tq->create_object().set("x", 1).set("name", "a");
        Obj q3 = tq->create_object().set("x", 2).set("name", "b");
        int64_t ns[] = {5, 3, 9, 3, 7, 1};
        double ds[] = {2.5, -1.0, 4.25, 0.5, 8.0, 3.0};
        const char* ss[] = {"e", "c", "a", "c", "b", "d"};
        for (int i = 0; i < 6; ++i) {
            Obj o = tp->create_object_with_primary_key(int64_t(i + 1));
            o.set(cn, ns[i]).set(cd, ds[i]).set(cs, StringData(ss[i]));
            o.set("q", (i % 3 == 0 ? q1 : i % 3 == 1 ? q2 : q3).get_key());
            auto ll = o.get_linklist("qs");
            ll.add(q2.get_key());
            if (i % 2)
                ll.add(q3.get_key());
            auto il = o.get_list<Int>("ints");
            for (int k = 0; k < i; ++k)
                il.add(int64_t((k * 7 + i) % 5));
            auto sl = o.get_list<String>("strs");
            sl.add(StringData(ss[(i + 1) % 6]));
            sl.add(StringData());
            auto dd = o.get_dictionary("dict");
            dd.insert("k" + std::to_string(i), int64_t(i * 2));
            dd.insert("z", int64_t(-i));
            o.set_any(tp->get_column_key("mix"), i % 2 ? Mixed(int64_t(i)) : Mixed("m"));
            if (i % 2)
                o.set(tp->get_column_key("t"), Timestamp(1000 * (7 - i), i));
            auto ml = o.get_list<Mixed>("ml");
            ml.insert_collection(0, CollectionType::List);
            ml.get_list(0)->add(Mixed(int64_t(i)));
            ml.insert_collection(1, CollectionType::Dictionary);
            ml.add(Mixed(int64_t(40 + i)));
            auto md = o.get_dictionary("md");
            md.insert_collection("k", CollectionType::Dictionary);
            md.get_dictionary("k")->insert("in", Mixed(int64_t(i)));
            md.insert_collection("a-longer-key-than-sso", CollectionType::List);
        }
        realm->commit_transaction();
    });

    // Table mode.
    Results all(realm, tp);
    report("table basics", [&] {
        std::printf("      size %zu mode %d type %d order %d\n", all.size(), int(all.get_mode()),
                    int(all.get_type()), int(all.is_in_table_order()));
        std::printf("      ids %s\n", ids_of(all).c_str());
        std::printf("      first %lld last %lld\n", (long long)all.first<Obj>()->get<Int>("id"),
                    (long long)all.last<Obj>()->get<Int>("id"));
        std::printf("      schema %s table %s\n", all.get_object_schema().name.c_str(),
                    std::string(all.get_table()->get_name()).c_str());
        std::printf("      any %s\n", all.get_any(2).to_string(100).c_str());
    });
    report("table oob", [&] { (void)all.get<Obj>(6); });
    report("table any oob", [&] { (void)all.get_any(60); });
    report("table index_of", [&] {
        std::printf("      %zu %zu\n", all.index_of(tp->get_object_with_primary_key(4)),
                    all.index_of(std::move(Query(tp).equal(cn, int64_t(9)))));
    });
    report("index other", [&] { (void)all.index_of(tq->get_object(0)); });
    report("index invalid", [&] { (void)all.index_of(Obj()); });
    report("table query", [&] { std::printf("      %zu\n", all.get_query().count()); });
    report("table view", [&] { std::printf("      %zu\n", all.get_tableview().size()); });

    // Sorting, distinct, limit, filter and their chains.
    report("sort n", [&] {
        Results s = all.sort({{"n", true}, {"d", false}});
        std::printf("      ids %s mode %d order %d\n", ids_of(s).c_str(), int(s.get_mode()),
                    int(s.is_in_table_order()));
    });
    report("sort link", [&] {
        Results s = all.sort({{"q.x", false}, {"id", true}});
        std::printf("      ids %s\n", ids_of(s).c_str());
    });
    report("sort bad prop", [&] { (void)all.sort({{"nope", true}}); });
    report("sort bad link", [&] { (void)all.sort({{"q.nope", true}}); });
    report("sort list", [&] { (void)all.sort({{"qs.x", true}}); });
    report("sort self obj", [&] { (void)all.sort({{"self", true}}); });
    report("sort trailing", [&] { (void)all.sort({{"q.", true}}); });
    report("sort on obj", [&] { (void)all.sort({{"q", true}}); });
    report("sort backlink", [&] {
        Results qs(realm, tq);
        (void)qs.sort({{"ps.n", true}});
    });
    report("sort none", [&] { std::printf("      %zu\n", all.sort(std::vector<std::pair<std::string, bool>>{}).size()); });
    report("distinct n", [&] {
        Results s = all.distinct({"n"});
        std::printf("      ids %s\n", ids_of(s).c_str());
    });
    report("distinct link", [&] {
        Results s = all.distinct({"q.name", "s"});
        std::printf("      ids %s\n", ids_of(s).c_str());
    });
    report("distinct bad", [&] { (void)all.distinct({"zz"}); });
    report("limit", [&] {
        Results s = all.sort({{"d", true}}).limit(3);
        std::printf("      ids %s\n", ids_of(s).c_str());
        Results s2 = s.limit(1);
        std::printf("      ids %s\n", ids_of(s2).c_str());
    });
    report("filter", [&] {
        Results s = all.filter(std::move(Query(tp).greater(cn, int64_t(3))));
        std::printf("      ids %s mode %d\n", ids_of(s).c_str(), int(s.get_mode()));
        Results s2 = s.sort({{"s", true}}).filter(std::move(Query(tp).less(cd, 5.0)));
        std::printf("      ids %s\n", ids_of(s2).c_str());
    });
    report("filter limit", [&] { (void)all.limit(2).filter(Query(tp)); });
    report("filter method", [&] {
        Results s = all.filter_by_method([](const Obj& o) { return o.get<Int>("n") % 3 == 0; });
        std::printf("      ids %s\n", ids_of(s).c_str());
    });
    report("ordering", [&] {
        DescriptorOrdering o;
        o.append_sort(SortDescriptor({{cs}}, {false}));
        o.append_limit(LimitDescriptor(4));
        Results s = all.apply_ordering(std::move(o));
        std::printf("      ids %s will %d\n", ids_of(s).c_str(), int(s.get_ordering().will_apply_limit()));
    });

    report("sort date", [&] {
        Results s = all.sort({{"t", true}, {"id", false}});
        std::printf("      ids %s\n", ids_of(s).c_str());
        Results d = all.distinct({"t"});
        std::printf("      distinct %s\n", ids_of(d).c_str());
    });
    report("freeze query", [&] {
        Results fresh(realm, Query(tp).less(cn, int64_t(8)), DescriptorOrdering());
        auto fr = realm->freeze();
        Results f = fresh.freeze(fr);
        std::printf("      mode %d frozen %d size %zu\n", int(f.get_mode()), int(f.is_frozen()), f.size());
        fr->close();
    });

    // Query and TableView modes.
    Results qr(realm, Query(tp).greater_equal(cn, int64_t(3)), DescriptorOrdering());
    report("query mode", [&] {
        std::printf("      size %zu mode %d ids %s\n", qr.size(), int(qr.get_mode()), ids_of(qr).c_str());
        std::printf("      first %lld\n", (long long)qr.first<Obj>()->get<Int>("id"));
    });
    report("tv mode", [&] {
        Results tr(realm, tp->where().less(cn, int64_t(6)).find_all());
        std::printf("      size %zu mode %d ids %s\n", tr.size(), int(tr.get_mode()), ids_of(tr).c_str());
        Results ts = tr.sort({{"n", false}});
        std::printf("      ids %s\n", ids_of(ts).c_str());
    });

    // Aggregates.
    report("agg int", [&] {
        std::printf("      max %s min %s sum %s avg %s\n", omix(all.max(cn)).c_str(), omix(all.min(cn)).c_str(),
                    omix(all.sum(cn)).c_str(), omix(all.average(cn)).c_str());
        std::printf("      named %s %s\n", omix(qr.max("d")).c_str(), omix(qr.average("d")).c_str());
    });
    report("agg date", [&] { std::printf("      %s\n", omix(all.max("t")).c_str()); });
    report("agg sum str", [&] { (void)all.sum(cs); });
    report("agg avg str", [&] { (void)all.average("s"); });
    report("agg bad name", [&] { (void)all.max("zz"); });
    report("agg empty", [&] {
        Results e = all.filter(std::move(Query(tp).greater(cn, int64_t(100))));
        std::printf("      %s %s %s\n", omix(e.max(cn)).c_str(), omix(e.sum(cn)).c_str(), omix(e.average(cd)).c_str());
    });
    report("agg tv", [&] {
        Results tr(realm, tp->where().find_all());
        std::printf("      %s %s\n", omix(tr.min(cd)).c_str(), omix(tr.sum(cd)).c_str());
    });

    // Collection mode: link lists, primitive lists, dictionaries, backlinks.
    Obj p2 = tp->get_object_with_primary_key(int64_t(6));
    Results ll(realm, std::shared_ptr<CollectionBase>(p2.get_linklist_ptr(tp->get_column_key("qs"))), DescriptorOrdering());
    report("lnklst", [&] {
        std::printf("      size %zu mode %d type %d\n", ll.size(), int(ll.get_mode()), int(ll.get_type()));
        std::printf("      names %s\n", ll.get<Obj>(1).get<String>("name").data());
        Results s = ll.sort({{"x", false}});
        std::printf("      sorted %s\n", s.get<Obj>(0).get<String>("name").data());
        std::printf("      max %s\n", omix(ll.max("x")).c_str());
        std::printf("      idx %zu\n", ll.index_of(tq->get_object(2)));
    });
    Results il(realm, p2.get_listbase_ptr(tp->get_column_key("ints")), DescriptorOrdering());
    report("int list", [&] {
        std::printf("      %s type %d\n", keys_of(il).c_str(), int(il.get_type()));
        Results s = il.sort({{"self", false}});
        std::printf("      desc %s\n", keys_of(s).c_str());
        Results dd = il.distinct({"self"});
        std::printf("      distinct %s\n", keys_of(dd).c_str());
        std::printf("      agg %s %s %s %s\n", omix(il.max()).c_str(), omix(il.min()).c_str(),
                    omix(il.sum()).c_str(), omix(il.average()).c_str());
        std::printf("      first %lld last %lld idx %zu\n", (long long)*il.first<Int>(),
                    (long long)*il.last<Int>(), il.index_of(Mixed(int64_t(4))));
        std::printf("      get %lld\n", (long long)il.get<Int>(1));
        Results lim = s.limit(2);
        std::printf("      lim %s\n", keys_of(lim).c_str());
    });
    report("prim sort two", [&] { (void)il.sort({{"self", true}, {"self", false}}); });
    report("prim sort key", [&] { (void)il.sort({{"x", true}}); });
    report("prim dist two", [&] { (void)il.distinct({"self", "self"}); });
    report("prim dist key", [&] { (void)il.distinct({"y"}); });
    report("prim obj get", [&] { (void)il.get<Obj>(0); });
    report("prim schema", [&] { (void)il.get_object_schema(); });
    Results sl(realm, p2.get_listbase_ptr(tp->get_column_key("strs")), DescriptorOrdering());
    report("str list", [&] {
        std::printf("      %s type %d\n", keys_of(sl).c_str(), int(sl.get_type()));
        std::printf("      max %s\n", omix(sl.max()).c_str());
    });
    report("str list sum", [&] { (void)sl.sum(); });
    report("str filter", [&] {
        Results f = sl.filter(std::move(sl.get_query().equal(ColKey(), StringData())));
        std::printf("      %zu\n", f.size());
    });
    Results dr(realm, p2.get_collection_ptr(tp->get_column_key("dict")), DescriptorOrdering());
    report("dict", [&] {
        std::printf("      %s type %d\n", keys_of(dr).c_str(), int(dr.get_type()));
        auto e = dr.get_dictionary_element(0);
        std::printf("      elem %s=%s\n", std::string(e.first).c_str(), e.second.to_string(100).c_str());
        Results s = dr.sort({{"self", true}});
        std::printf("      sorted %s\n", keys_of(s).c_str());
        std::printf("      sum %s\n", omix(dr.sum()).c_str());
    });
    report("dict elem oob", [&] { (void)dr.get_dictionary_element(9); });

    report("nested list", [&] {
        Obj o = tp->get_object_with_primary_key(int64_t(3));
        Results ml(realm, o.get_listbase_ptr(tp->get_column_key("ml")), DescriptorOrdering());
        List inner = ml.get_list(0);
        std::printf("      %zu %s\n", inner.size(), inner.get_any(0).to_string(100).c_str());
        object_store::Dictionary d = ml.get_dictionary(1);
        std::printf("      dict %zu\n", d.size());
        std::printf("      any %s\n", ml.get_any(2).to_string(100).c_str());
    });
    report("nested wrong", [&] {
        Obj o = tp->get_object_with_primary_key(int64_t(3));
        Results ml(realm, o.get_listbase_ptr(tp->get_column_key("ml")), DescriptorOrdering());
        (void)ml.get_list(2);
    });
    report("nested dict", [&] {
        Obj o = tp->get_object_with_primary_key(int64_t(3));
        Results md(realm, o.get_collection_ptr(tp->get_column_key("md")), DescriptorOrdering());
        std::printf("      size %zu\n", md.size());
        for (size_t i = 0; i < md.size(); ++i) {
            auto e = md.get_dictionary_element(i);
            std::printf("      key %s\n", std::string(e.first).c_str());
        }
        object_store::Dictionary inner = md.get_dictionary(1);
        std::printf("      inner %zu %s\n", inner.size(), inner.get_any("in").to_string(100).c_str());
        List l = md.get_list(0);
        std::printf("      list %zu\n", l.size());
    });

    // Snapshot and freeze.
    report("snapshot", [&] {
        Results s = qr.snapshot();
        std::printf("      mode %d size %zu ids %s\n", int(s.get_mode()), s.size(), ids_of(s).c_str());
        Results s2 = Results(qr).snapshot();
        std::printf("      mode %d size %zu\n", int(s2.get_mode()), s2.size());
        Results s3 = il.snapshot();
        std::printf("      list mode %d size %zu\n", int(s3.get_mode()), s3.size());
        Results s4 = all.snapshot();
        std::printf("      table mode %d\n", int(s4.get_mode()));
    });
    report("freeze", [&] {
        auto fr = realm->freeze();
        Results f = qr.freeze(fr);
        std::printf("      frozen %d size %zu ids %s\n", int(f.is_frozen()), f.size(), ids_of(f).c_str());
        Results fs = f.sort({{"n", true}});
        std::printf("      sorted frozen %d ids %s\n", int(fs.is_frozen()), ids_of(fs).c_str());
        Results fl = il.freeze(fr);
        std::printf("      list %s\n", keys_of(fl).c_str());
        Results ft = all.freeze(fr);
        std::printf("      table %zu\n", ft.size());
        Results fe = Results().freeze(fr);
        std::printf("      empty %zu\n", fe.size());
        try {
            auto tok = f.add_notification_callback([](CollectionChangeSet) {});
            std::printf("      notify frozen ok\n");
        }
        catch (const std::exception& e) {
            std::printf("      notify frozen -> [%s]\n", e.what());
        }
        fr->close();
    });

    // Notifications without a notifier, and on a frozen Results.
    report("notify off", [&] {
        auto tok = qr.add_notification_callback([](CollectionChangeSet) {});
    });

    // Writes: clear and change detection.
    report("clear no write", [&] { all.clear(); });
    report("clear list", [&] {
        realm->begin_transaction();
        Results lr(realm,
                   std::shared_ptr<CollectionBase>(
                       tp->get_object_with_primary_key(int64_t(2)).get_linklist_ptr(tp->get_column_key("qs"))),
                   DescriptorOrdering());
        lr.clear();
        std::printf("      %zu %zu\n", lr.size(), tq->size());
        realm->commit_transaction();
    });
    report("clear query", [&] {
        realm->begin_transaction();
        Results q2(realm, Query(tp).less(cn, int64_t(4)), DescriptorOrdering());
        q2.clear();
        std::printf("      %zu %zu\n", q2.size(), all.size());
        realm->commit_transaction();
    });
    report("after clear", [&] {
        std::printf("      qr %zu ids %s\n", qr.size(), ids_of(qr).c_str());
        std::printf("      il %s\n", keys_of(il).c_str());
    });
    report("clear table", [&] {
        realm->begin_transaction();
        Results t2(realm, tq);
        t2.clear();
        std::printf("      %zu\n", tq->size());
        realm->cancel_transaction();
    });

    // Copy, move and assignment keep the backing.
    report("copy move", [&] {
        Results a(qr);
        Results b(std::move(a));
        Results c;
        c = b;
        Results d;
        d = std::move(c);
        std::printf("      %zu %zu %d\n", b.size(), d.size(), int(d.get_mode()));
    });

    // Deleted parent and invalidated realm.
    report("deleted parent", [&] {
        realm->begin_transaction();
        Obj o = tp->get_object_with_primary_key(int64_t(1));
        Results pl(realm, o.get_listbase_ptr(tp->get_column_key("ints")), DescriptorOrdering());
        o.remove();
        std::printf("      valid %d\n", int(pl.is_valid()));
        try {
            (void)pl.size();
        }
        catch (const std::exception& e) {
            std::printf("      size -> [%s]\n", e.what());
        }
        realm->cancel_transaction();
    });
    report("invalidated", [&] {
        realm->invalidate();
        std::printf("      valid %d\n", int(all.is_valid()));
        (void)all.size();
    });
    report("closed", [&] {
        Results k(keep, keep->read_group().get_table("class_P"));
        std::printf("      %zu\n", k.size());
        keep->close();
        std::printf("      valid %d\n", int(k.is_valid()));
        (void)k.size();
    });
    realm->close();
}

#include <realm/parser/keypath_mapping.hpp>

static void keypath_mapping_checks()
{
    using namespace realm;
    using query_parser::KeyPathMapping;
    std::printf("keypath_mapping:\n");
    auto report = [](const char* what, auto&& f) {
        std::printf("    %s:\n", what);
        alloc_begin();
        try {
            f();
            alloc_end(what);
            std::printf("      -> ok\n");
        }
        catch (const std::exception& e) {
            alloc_end(what);
            std::printf("      -> %s [%s]\n", util::demangle(typeid(e).name()).c_str(), e.what());
        }
    };
    auto opt = [](const util::Optional<std::string>& o) {
        return o ? "'" + *o + "'" : std::string("none");
    };
    Group g;
    TableRef tp = g.add_table("class_Person");
    TableRef tq = g.add_table("class_AVeryLongClassNameForMapping");
    ColKey ca = tp->add_column(type_Int, "age");
    ColKey cl = tp->add_column(type_Int, "a_rather_long_column_name_here");
    ColKey clk = tp->add_column(*tq, "friend_link_column");
    tq->add_column(type_Int, "x");
    for (int i = 0; i < 5; ++i) {
        auto o = tp->create_object().set(ca, i).set(cl, i * 10);
        o.set(clk, tq->create_object().set("x", i).get_key());
    }
    (void)tp->get_column_key("age");

    struct Probe : KeyPathMapping {
        size_t n1() const { return m_mapping.size(); }
        size_t n2() const { return m_table_mappings.size(); }
        size_t b1() const { return m_mapping.bucket_count(); }
        size_t b2() const { return m_table_mappings.bucket_count(); }
    };
    std::string long_name = "a_rather_long_column_name_here";
    {
        Probe m;
        report("empty lookups", [&] {
            std::printf("      long has %d get %s rm %d\n", int(m.has_mapping(tp, "a_name_longer_than_fifteen")),
                        opt(m.get_mapping(tp->get_key(), "a_name_longer_than_fifteen")).c_str(),
                        int(m.remove_mapping(tp, "a_name_longer_than_fifteen")));
            std::printf("      has %d get %s hast %d gett %s rm %d rmt %d\n", int(m.has_mapping(tp, "x")),
                        opt(m.get_mapping(tp->get_key(), "x")).c_str(), int(m.has_table_mapping("x")),
                        opt(m.get_table_mapping("x")).c_str(), int(m.remove_mapping(tp, "x")),
                        int(m.remove_table_mapping("x")));
        });
        report("add short", [&] { std::printf("      %d\n", int(m.add_mapping(tp, "yrs", "age"))); });
        report("add long", [&] {
            std::printf("      %d\n", int(m.add_mapping(tp, "an_alias_that_is_long_enough", long_name)));
        });
        report("add dup short", [&] { std::printf("      %d\n", int(m.add_mapping(tp, "yrs", "other"))); });
        report("add dup long", [&] {
            std::printf("      %d\n",
                        int(m.add_mapping(tp, "an_alias_that_is_long_enough", "another_long_target_name_x")));
        });
        report("add other table", [&] { std::printf("      %d\n", int(m.add_mapping(tq, "yrs", "x"))); });
        report("lookups", [&] {
            std::printf("      has %d %d %d get %s %s %s\n", int(m.has_mapping(tp, "yrs")),
                        int(m.has_mapping(tq, "yrs")), int(m.has_mapping(tp, "nope_but_quite_long_string")),
                        opt(m.get_mapping(tp->get_key(), "an_alias_that_is_long_enough")).c_str(),
                        opt(m.get_mapping(tq->get_key(), "yrs")).c_str(),
                        opt(m.get_mapping(TableKey(12345), "yrs")).c_str());
        });
        report("grow", [&] {
            for (int i = 0; i < 40; ++i)
                m.add_mapping(tp, "alias_number_" + std::to_string(i) + "_padding", "target_" + std::to_string(i));
            std::printf("      n %zu buckets %zu\n", m.n1(), m.b1());
            std::string all;
            for (int i = 0; i < 40; i += 7)
                all += opt(m.get_mapping(tp->get_key(), "alias_number_" + std::to_string(i) + "_padding")) + " ";
            std::printf("      %s\n", all.c_str());
        });
        report("remove", [&] {
            std::printf("      %d %d %d n %zu\n", int(m.remove_mapping(tp, "yrs")),
                        int(m.remove_mapping(tp, "yrs")),
                        int(m.remove_mapping(tp, "alias_number_3_padding")), m.n1());
        });
        report("translate", [&] {
            std::printf("      '%s' '%s' '%s'\n", m.translate(tp, "an_alias_that_is_long_enough").c_str(),
                        m.translate(tq, "yrs").c_str(), m.translate(tp, "unmapped_identifier_long").c_str());
            LinkChain lc(tp);
            std::printf("      lc '%s'\n", m.translate(lc, "alias_number_5_padding").c_str());
        });
        report("chain", [&] {
            m.add_mapping(tp, "c0", "c1");
            m.add_mapping(tp, "c1", "a_long_intermediate_name_c2");
            m.add_mapping(tp, "a_long_intermediate_name_c2", "age");
            std::printf("      '%s'\n", m.translate(tp, "c0").c_str());
        });
        report("loop", [&] {
            m.add_mapping(tp, "loop_a", "loop_b_long_long_long_name");
            m.add_mapping(tp, "loop_b_long_long_long_name", "loop_a");
            std::printf("      '%s'\n", m.translate(tp, "loop_a").c_str());
        });
        report("long chain ok", [&] {
            Probe k;
            for (int i = 0; i < 51; ++i)
                k.add_mapping(tp, "h" + std::to_string(i), "h" + std::to_string(i + 1));
            std::printf("      '%s'\n", k.translate(tp, "h0").c_str());
            k.add_mapping(tp, "h51", "h52");
            std::printf("      '%s'\n", k.translate(tp, "h0").c_str());
        });
        report("query", [&] {
            std::vector<Mixed> args;
            auto q = tp->query("yrs2 > 2 && an_alias_that_is_long_enough >= 10", args, [&] {
                KeyPathMapping k = m;
                k.add_mapping(tp, "yrs2", "age");
                return k;
            }());
            std::printf("      %zu\n", q.count());
        });
        report("query loop", [&] {
            std::vector<Mixed> args;
            std::printf("      %zu\n", tp->query("loop_a > 2", args, m).count());
        });
    }
    {
        Probe m;
        report("table add", [&] {
            std::printf("      %d %d %d %d\n", int(m.add_table_mapping(tp, "Human")),
                        int(m.add_table_mapping(tq, "ShortQ")), int(m.add_table_mapping(tp, "Human")),
                        int(m.add_table_mapping(tq, "A_long_table_alias_for_q_class")));
            std::printf("      self %d %d n %zu\n", int(m.add_table_mapping(tp, "class_Person")),
                        int(m.add_table_mapping(tp, "Person")), m.n2());
        });
        report("table lookups", [&] {
            std::printf("      %d %d %s %s %s\n", int(m.has_table_mapping("Human")),
                        int(m.has_table_mapping("Nope")), opt(m.get_table_mapping("Human")).c_str(),
                        opt(m.get_table_mapping("A_long_table_alias_for_q_class")).c_str(),
                        opt(m.get_table_mapping("Missing_but_long_table_name")).c_str());
        });
        report("translate table", [&] {
            std::printf("      '%s' '%s' '%s' '%s'\n", m.translate_table_name("Human").c_str(),
                        m.translate_table_name("A_long_table_alias_for_q_class").c_str(),
                        m.translate_table_name("Dog").c_str(),
                        m.translate_table_name("SomeUnmappedClassNameLongerThanFifteen").c_str());
            std::string huge(70, 'z');
            std::printf("      '%s'\n", m.translate_table_name(huge).c_str());
            std::printf("      '%s'\n", m.translate_table_name("").c_str());
            std::printf("      '%s'\n", m.translate_table_name(std::string_view()).c_str());
        });
        report("table grow", [&] {
            for (int i = 0; i < 30; ++i)
                m.add_table_mapping(i % 2 ? tp : tq, "table_alias_number_" + std::to_string(i));
            std::printf("      n %zu buckets %zu dup %d\n", m.n2(), m.b2(),
                        int(m.add_table_mapping(tp, "table_alias_number_4")));
            std::printf("      %s %s\n", opt(m.get_table_mapping("table_alias_number_7")).c_str(),
                        m.translate_table_name("table_alias_number_8").c_str());
        });
        report("table remove", [&] {
            std::printf("      %d %d %d n %zu\n", int(m.remove_table_mapping("Human")),
                        int(m.remove_table_mapping("Human")), int(m.remove_table_mapping("table_alias_number_9")),
                        m.n2());
        });
        report("table chain", [&] {
            Probe k;
            k.add_table_mapping(tp, "T0");
            std::printf("      '%s'\n", k.translate_table_name("T0").c_str());
        });
        report("table loop", [&] {
            KeyPathMapping k;
            // A loop needs aliases whose real names map onward: a table named
            // like an alias.
            TableRef ta = g.add_table("Alias_one_long_table_name");
            TableRef tb = g.add_table("Alias_two");
            k.add_table_mapping(ta, "Alias_two");
            k.add_table_mapping(tb, "Alias_one_long_table_name");
            std::printf("      '%s'\n", k.translate_table_name("Alias_two").c_str());
        });
        report("backlink query", [&] {
            KeyPathMapping k;
            k.add_table_mapping(tp, "Human");
            k.add_mapping(tp, "pal", "friend_link_column");
            std::vector<Mixed> args;
            auto q = tq->query("@links.Human.pal.age > 1", args, k);
            std::printf("      %zu\n", q.count());
        });
        report("stale table", [&] {
            KeyPathMapping k;
            TableRef tz = g.add_table("class_Gone");
            TableKey key = tz->get_key();
            g.remove_table(key);
            k.add_mapping(tz, "a", "b");
        });
    }
}

#include <realm/parser/driver.hpp>
#include <realm/parser/generated/query_bison.hpp>
#include <unistd.h>

struct yy_buffer_state;
yy::parser::symbol_type yylex(void* yyscanner);
int yylex_init(void** scanner);
int yylex_init_extra(void* extra, void** scanner);
int yylex_destroy(void* scanner);
yy_buffer_state* yy_scan_string(const char* str, void* scanner);
yy_buffer_state* yy_scan_bytes(const char* bytes, int len, void* scanner);
yy_buffer_state* yy_scan_buffer(char* base, size_t size, void* scanner);
yy_buffer_state* yy_create_buffer(FILE* file, int size, void* scanner);
void yy_delete_buffer(yy_buffer_state* b, void* scanner);
void yy_flush_buffer(yy_buffer_state* b, void* scanner);
void yy_switch_to_buffer(yy_buffer_state* b, void* scanner);
void yypush_buffer_state(yy_buffer_state* b, void* scanner);
void yypop_buffer_state(void* scanner);
void yyrestart(FILE* f, void* scanner);
void* yyget_extra(void* scanner);
void yyset_extra(void* extra, void* scanner);
int yyget_lineno(void* scanner);
void yyset_lineno(int n, void* scanner);
int yyget_column(void* scanner);
void yyset_column(int n, void* scanner);
FILE* yyget_in(void* scanner);
void yyset_in(FILE* f, void* scanner);
FILE* yyget_out(void* scanner);
void yyset_out(FILE* f, void* scanner);
int yyget_leng(void* scanner);
char* yyget_text(void* scanner);
int yyget_debug(void* scanner);
void yyset_debug(int d, void* scanner);

// Mirrors of the flex-generated structs (query_flex.cpp), read only, so the
// probe can see buffer sizes: flex allocates with malloc, which the alloc log
// does not record.
struct FlexBufMirror {
    FILE* input_file;
    char* ch_buf;
    char* buf_pos;
    int buf_size;
    int n_chars;
    int is_our_buffer, is_interactive, at_bol, bs_lineno, bs_column, fill_buffer, buffer_status;
};
struct FlexGutsHead {
    void* extra;
    FILE* in;
    FILE* out;
    size_t stack_top;
    size_t stack_max;
    FlexBufMirror** stack;
};
static void flex_state(const char* what, void* sc)
{
    auto g = static_cast<FlexGutsHead*>(sc);
    std::printf("      %s: stack %zu/%zu", what, g->stack_top, g->stack_max);
    if (g->stack && g->stack[g->stack_top]) {
        auto b = g->stack[g->stack_top];
        std::printf(" buf_size %d n_chars %d our %d interactive %d", b->buf_size, b->n_chars, b->is_our_buffer,
                    b->is_interactive);
    }
    std::printf("\n");
}

static void query_flex_checks()
{
    using namespace realm;
    std::printf("query_flex:\n");
    auto report = [](const char* what, auto&& f) {
        std::printf("    %s:\n", what);
        alloc_begin();
        try {
            f();
            alloc_end(what);
            std::printf("      -> ok\n");
        }
        catch (const std::exception& e) {
            alloc_end(what);
            std::printf("      -> %s [%s]\n", util::demangle(typeid(e).name()).c_str(), e.what());
        }
    };
    // All tokens of the current buffer, one line.
    auto drain = [](void* sc, int max = 400) {
        std::string out;
        for (int i = 0; i < max; ++i) {
            yy::parser::symbol_type t = yylex(sc);
            int k = int(t.kind());
            out += std::to_string(k);
            if (k >= int(yy::parser::symbol_kind::SYM_ID) && k <= int(yy::parser::symbol_kind::SYM_BACKLINK))
                out += "'" + t.value.as<std::string>() + "'";
            out += " ";
            if (k == 0)
                break;
        }
        std::printf("      %s\n", out.c_str());
    };
    const char* all_tokens =
        "a + b - c * d / e == f = g in h IN i != j <> k < l > m [ ] , ( ) { } . <= =< >= => && and AND || or OR "
        "! not NOT any ANY some SOME all ALL none NONE beginswith ENDSWITH Contains text LIKE between geowithin "
        "TRUEPREDICATE falsepredicate sort distinct limit bin binary obj asc ascending desc descending subquery "
        "geobox geopolygon geocircle @size @count @max @min @sum @avg @links @type @keys @values FIRST first LAST "
        "last SIZE size [c] true TRUE false FALSE inf -infinity +nan NULL nil "
        "uuid(3b241101-e2bb-4255-8caf-4136c566a962) oid(5f0f3ebd2d5e5a0e1c3e7a4b) T12:34 2021-01-02@03:04:05 "
        "2021-01-02T03:04:05:678 O12 L3:4 123 $0 $K1 -45 0x1F 1.5 2e10f -.5e-3 B64\"aGVsbG8=\" \"str\\\"ing\" "
        "'sq\\u00e9' an_identifier_longer_than_fifteen with\\ space caf\xc3\xa9 $dollar";
    report("tokens", [&] {
        void* sc = nullptr;
        std::printf("      init %d\n", yylex_init(&sc));
        yy_scan_string(all_tokens, sc);
        drain(sc);
        // lineno/column are not printed: yy_scan_buffer never initialises them.
        std::printf("      leng %d text '%s'\n", yyget_leng(sc), yyget_text(sc));
        yylex_destroy(sc);
    });
    report("long strings", [&] {
        void* sc = nullptr;
        yylex_init_extra((void*)0x1234, &sc);
        std::printf("      extra %p\n", yyget_extra(sc));
        std::string q = "\"" + std::string(40, 'x') + "\" " + std::string(30, 'y') + " 12345678901234567890 '" +
                        std::string(17, 'z') + "' @links uuid(00000000-0000-0000-0000-000000000000)";
        yy_scan_bytes(q.data(), int(q.size()), sc);
        drain(sc);
        yylex_destroy(sc);
    });
    report("invalid", [&] {
        void* sc = nullptr;
        yylex_init(&sc);
        yy_buffer_state* ib = yy_scan_string("a == #", sc);
        try {
            drain(sc);
        }
        catch (const std::exception& e) {
            std::printf("      %s [%s] leng %d\n", util::demangle(typeid(e).name()).c_str(), e.what(),
                        yyget_leng(sc));
        }
        yy_delete_buffer(ib, sc);
        ib = yy_scan_string("x ^", sc);
        try {
            drain(sc);
        }
        catch (const yy::parser::syntax_error& e) {
            std::printf("      syntax_error [%s]\n", e.what());
        }
        yy_delete_buffer(ib, sc);
        ib = yy_scan_string("\x01", sc);
        try {
            drain(sc);
        }
        catch (const std::exception& e) {
            std::printf("      [%zu] %s\n", std::strlen(e.what()), e.what() + 19);
        }
        yylex_destroy(sc);
    });
    report("nul and buffers", [&] {
        void* sc = nullptr;
        yylex_init(&sc);
        char buf[] = {'a', ' ', 'b', '\0', 'c', ' ', '1', '\0', '\0'};
        auto b = yy_scan_buffer(buf, sizeof(buf), sc);
        std::printf("      bad %d\n", yy_scan_buffer(buf, 1, sc) == nullptr);
        try {
            drain(sc);
        }
        catch (const std::exception& e) {
            std::printf("      [%zu]\n", std::strlen(e.what()));
        }
        yy_delete_buffer(b, sc);
        auto b1 = yy_scan_string("one two", sc);
        yy::parser::symbol_type t1 = yylex(sc);
        std::printf("      first %s\n", t1.value.as<std::string>().c_str());
        // yy_scan_string replaces the current buffer (b1 stays allocated).
        auto b2 = yy_scan_string("@max 3", sc);
        drain(sc);
        yy_switch_to_buffer(b1, sc);
        drain(sc);
        yy_delete_buffer(b2, sc);
        yy_flush_buffer(b1, sc);
        drain(sc);
        yyset_lineno(7, sc);
        yyset_column(9, sc);
        std::printf("      lineno %d col %d\n", yyget_lineno(sc), yyget_column(sc));
        yylex_destroy(sc);
    });
    report("file input", [&] {
        // Input through a FILE: yy_get_next_buffer reads, moves and grows.
        std::string big;
        for (int i = 0; i < 3000; ++i)
            big += "name_" + std::to_string(i) + " == " + std::to_string(i * 7) + " && ";
        big += "\"" + std::string(20000, 's') + "\" last";
        FILE* f = fmemopen(big.data(), big.size(), "r");
        void* sc = nullptr;
        yylex_init(&sc);
        yyset_in(f, sc);
        std::printf("      in set %d out %d\n", yyget_in(sc) == f, yyget_out(sc) == nullptr);
        std::string sum;
        size_t n = 0, strsize = 0;
        unsigned long h = 0;
        for (;;) {
            yy::parser::symbol_type t = yylex(sc);
            int k = int(t.kind());
            if (n == 0 || n == 5000 || k == int(yy::parser::symbol_kind::SYM_STRING))
                flex_state(n == 0 ? "first" : k == 0 ? "end" : "at", sc);
            ++n;
            h = h * 31 + unsigned(k);
            if (k == int(yy::parser::symbol_kind::SYM_STRING))
                strsize = t.value.as<std::string>().size();
            if (k == 0)
                break;
        }
        std::printf("      tokens %zu hash %lx string %zu out %d\n", n, h, strsize, yyget_out(sc) == stdout);
        FILE* f2 = fmemopen((void*)"x < 2", 5, "r");
        yyrestart(f2, sc);
        drain(sc);
        flex_state("restart", sc);
        // Interactive buffers read one line at a time through getc.
        FILE* f3 = fmemopen((void*)"a = x\nb\n\"cc\"", 12, "r");
        auto ib = yy_create_buffer(f3, 16, sc);
        reinterpret_cast<FlexBufMirror*>(ib)->is_interactive = 1;
        yypush_buffer_state(ib, sc);
        drain(sc);
        flex_state("interactive", sc);
        yypop_buffer_state(sc);
        fclose(f3);
        // Many pushed buffers grow the buffer stack by 8 at a time.
        std::vector<FILE*> files;
        for (int i = 0; i < 11; ++i) {
            files.push_back(fmemopen((void*)(i % 2 ? "x" : "@sum"), i % 2 ? 1 : 4, "r"));
            yypush_buffer_state(yy_create_buffer(files.back(), 32, sc), sc);
        }
        flex_state("pushed", sc);
        drain(sc);
        for (int i = 0; i < 11; ++i)
            yypop_buffer_state(sc);
        flex_state("popped", sc);
        for (FILE* pf : files)
            fclose(pf);
        auto cb = yy_create_buffer(f, 64, sc);
        yy_delete_buffer(cb, sc);
        yylex_destroy(sc);
        fclose(f2);
        fclose(f);
    });
    report("debug", [&] {
        char path[] = "/tmp/rflexXXXXXX";
        int fd = mkstemp(path);
        if (fd < 0)
            throw std::runtime_error("debug: mkstemp failed");
        std::fflush(stderr);
        int saved = dup(2);
        if (saved < 0 || dup2(fd, 2) < 0) {
            if (saved >= 0)
                close(saved);
            close(fd);
            unlink(path);
            throw std::runtime_error("debug: stderr capture failed");
        }
        void* sc = nullptr;
        yylex_init(&sc);
        yyset_debug(1, sc);
        std::printf("      debug %d\n", yyget_debug(sc));
        yy_scan_string("ab == 'q' \x01", sc);
        try {
            drain(sc);
        }
        catch (const std::exception&) {
        }
        yylex_destroy(sc);
        std::fflush(stderr);
        dup2(saved, 2);
        close(saved);
        std::string text;
        char b[512];
        ssize_t r;
        lseek(fd, 0, SEEK_SET);
        while ((r = read(fd, b, sizeof b)) > 0)
            text.append(b, size_t(r));
        close(fd);
        unlink(path);
        std::printf("%s", text.c_str());
    });
    report("queries", [&] {
        Group g;
        TableRef t = g.add_table("class_T");
        ColKey ci = t->add_column(type_Int, "i");
        ColKey cs = t->add_column(type_String, "s");
        for (int i = 0; i < 4; ++i)
            t->create_object().set(ci, i).set(cs, std::string("v") + std::to_string(i));
        std::vector<Mixed> args{Mixed(2)};
        std::printf("      %zu %zu %zu\n", t->query("i > $0", args).count(),
                    t->query("s BEGINSWITH[c] 'V' AND i != 3", args).count(),
                    t->query("i IN {1, 2, 9} SORT(i DESC) LIMIT(5)", args).count());
        try {
            t->query("i > 1 ~", args);
        }
        catch (const std::exception& e) {
            std::printf("      %s\n", e.what());
        }
    });
}

// --- unit 133: parser/generated/query_bison.cpp ------------------------------

// The parser's private members, reached through explicit instantiation
// (which skips access checks; driver.hpp came in before `private` was
// redefined).
namespace bison_rob {
template <typename Tag, typename Tag::type M>
struct BisonRob {
    friend typename Tag::type bison_get(Tag)
    {
        return M;
    }
};
#define BISON_ROB(NAME, CLASS, TYPE, MEMBER)                                                                       \
    struct NAME {                                                                                                  \
        using type = TYPE CLASS::*;                                                                                \
        friend type bison_get(NAME);                                                                               \
    };                                                                                                             \
    template struct BisonRob<NAME, &CLASS::MEMBER>;
using namespace realm;
using namespace realm::query_parser;
BISON_ROB(TofV, TrueOrFalseNode, bool, true_or_false)
BISON_ROB(CComp, ConstantNode, std::optional<ExpressionComparisonType>, m_comp_type)
BISON_ROB(CTable, ConstantNode, std::optional<std::string>, m_target_table)
BISON_ROB(CDecode, ConstantNode, std::string, m_decode_buffer)
BISON_ROB(LComp, ListNode, util::Optional<ExpressionComparisonType>, m_comp_type)
BISON_ROB(PIdent, PropertyNode, std::string, identifier)
BISON_ROB(PathArg, PathNode, std::string, arg)
BISON_ROB(PathBl, PathNode, std::string, backlink_str)
BISON_ROB(PathBn, PathNode, int, backlink)
BISON_ROB(AType, AggrNode, AggrNode::Type, type)
BISON_ROB(AProp, AggrNode, PropertyNode*, property)
BISON_ROB(LAName, LinkAggrNode, std::string, prop_name)
BISON_ROB(DBuf, ParserDriver, std::string, parse_buffer)
BISON_ROB(DErr, ParserDriver, std::string, error_string)
BISON_ROB(DPErr, ParserDriver, bool, parse_error)
BISON_ROB(DStore, ParserDriver::ParserNodeStore, std::vector<std::unique_ptr<ParserNode>>, m_store)
#define BISON_ROBF(NAME, TYPE, MEMBER)                                                                         \
    struct NAME {                                                                                                  \
        using type = TYPE;                                                                                         \
        friend type bison_get(NAME);                                                                               \
    };                                                                                                             \
    template struct BisonRob<NAME, &MEMBER>;
BISON_ROBF(YTnamerr, std::string (*)(const char*), yy::parser::yytnamerr_)
BISON_ROBF(YArgs, int (yy::parser::*)(const yy::parser::context&, yy::parser::symbol_kind_type*, int) const,
           yy::parser::yy_syntax_error_arguments_)
BISON_ROBF(YMsg, std::string (yy::parser::*)(const yy::parser::context&) const, yy::parser::yysyntax_error_)
BISON_ROBF(YGoto, unsigned char (*)(unsigned char, int), yy::parser::yy_lr_goto_state_)
BISON_ROBF(YPact, bool (*)(int), yy::parser::yy_pact_value_is_default_)
BISON_ROBF(YTable, bool (*)(int), yy::parser::yy_table_value_is_error_)
BISON_ROBF(YPop, void (yy::parser::*)(int), yy::parser::yypop_)
} // namespace bison_rob
#define BF(TAG) (bison_get(bison_rob::TAG{}))
#define BR(obj, TAG) ((obj).*bison_get(bison_rob::TAG{}))

// The parse tree, field by field.
static void bison_dump(std::string& o, realm::query_parser::ParserNode* n);
static void bison_dump_path(std::string& o, const realm::Path& p)
{
    o += "[";
    for (auto& e : p) {
        if (e.is_key())
            o += "k'" + e.get_key() + "'";
        else if (e.is_ndx())
            o += "i" + std::to_string(e.get_ndx());
        else if (e.is_all())
            o += "*";
        else
            o += "?";
        o += " ";
    }
    o += "]";
}
static void bison_dump(std::string& o, realm::query_parser::ParserNode* n)
{
    using namespace realm::query_parser;
    auto opt = [](auto& v) { return v ? std::to_string(int(*v)) : std::string("-"); };
    if (!n) {
        o += "null";
        return;
    }
    if (auto x = dynamic_cast<LogicalNode*>(n)) {
        o += dynamic_cast<AndNode*>(n) ? "And(" : "Or(";
        for (auto c : x->children) {
            bison_dump(o, c);
            o += ",";
        }
        o += ")";
    }
    else if (auto x = dynamic_cast<NotNode*>(n)) {
        o += "Not(";
        bison_dump(o, x->query);
        o += ")";
    }
    else if (auto x = dynamic_cast<TrueOrFalseNode*>(n)) {
        o += BR(*x, TofV) ? "TRUE" : "FALSE";
    }
    else if (auto x = dynamic_cast<EqualityNode*>(n)) {
        o += "Eq" + std::to_string(int(x->op)) + (x->case_sensitive ? "" : "[c]") + "(";
        bison_dump(o, x->values[0]);
        o += ",";
        bison_dump(o, x->values[1]);
        o += ")";
    }
    else if (auto x = dynamic_cast<RelationalNode*>(n)) {
        o += "Rel" + std::to_string(int(x->op)) + "(";
        bison_dump(o, x->values[0]);
        o += ",";
        bison_dump(o, x->values[1]);
        o += ")";
    }
    else if (auto x = dynamic_cast<StringOpsNode*>(n)) {
        o += "Str" + std::to_string(int(x->op)) + (x->case_sensitive ? "" : "[c]") + "(";
        bison_dump(o, x->values[0]);
        o += ",";
        bison_dump(o, x->values[1]);
        o += ")";
    }
    else if (auto x = dynamic_cast<BetweenNode*>(n)) {
        o += "Between(";
        bison_dump(o, x->prop);
        o += ",";
        bison_dump(o, x->limits);
        o += ")";
    }
    else if (auto x = dynamic_cast<GeoWithinNode*>(n)) {
        o += "GeoWithin(";
        bison_dump(o, x->prop);
        o += ",";
        bison_dump(o, x->geo);
        o += ",'" + x->argument + "')";
    }
    else if (auto x = dynamic_cast<OperationNode*>(n)) {
        o += std::string("Op") + x->m_op + "(";
        bison_dump(o, x->m_left);
        o += ",";
        bison_dump(o, x->m_right);
        o += ")";
    }
    else if (auto x = dynamic_cast<ConstantNode*>(n)) {
        o += "C" + std::to_string(int(x->type)) + "'" + x->text + "'" + opt(BR(*x, CComp));
        if (BR(*x, CTable))
            o += "@'" + *BR(*x, CTable) + "'";
        if (!BR(*x, CDecode).empty())
            o += "!";
    }
    else if (auto x = dynamic_cast<ListNode*>(n)) {
        o += "List" + opt(BR(*x, LComp)) + "{";
        for (auto c : x->elements) {
            bison_dump(o, c);
            o += ",";
        }
        o += "}";
    }
    else if (auto x = dynamic_cast<PropertyNode*>(n)) {
        o += "Prop" + opt(x->comp_type) + "(";
        bison_dump(o, x->path);
        o += ",";
        bison_dump(o, x->post_op);
        o += ")";
        if (!BR(*x, PIdent).empty())
            o += "!";
    }
    else if (auto x = dynamic_cast<PathNode*>(n)) {
        o += "Path";
        bison_dump_path(o, x->path_elems);
        o += "'" + BR(*x, PathArg) + "''" + BR(*x, PathBl) + "'" + std::to_string(BR(*x, PathBn));
    }
    else if (auto x = dynamic_cast<PostOpNode*>(n)) {
        o += "Post" + std::to_string(int(x->op_type)) + "'" + x->op_name + "'";
    }
    else if (auto x = dynamic_cast<LinkAggrNode*>(n)) {
        o += "LinkAggr" + std::to_string(int(BR(*x, AType))) + "(";
        bison_dump(o, BR(*x, AProp));
        o += ",'" + BR(*x, LAName) + "')";
    }
    else if (auto x = dynamic_cast<ListAggrNode*>(n)) {
        o += "ListAggr" + std::to_string(int(BR(*x, AType))) + "(";
        bison_dump(o, BR(*x, AProp));
        o += ")";
    }
    else if (auto x = dynamic_cast<SubqueryNode*>(n)) {
        o += "Subq(";
        bison_dump(o, x->prop);
        o += ",'" + x->variable_name + "',";
        bison_dump(o, x->subquery);
        o += ")";
    }
    else if (auto x = dynamic_cast<GeospatialNode*>(n)) {
        o += "Geo" + std::to_string(int(x->m_geo.get_type())) + "{";
        for (auto& l : x->m_points) {
            for (auto& p : l)
                o += realm::util::format("(%1 %2 %3)", p.longitude, p.latitude, p.get_altitude().value_or(-999));
            o += ";";
        }
        o += "}";
    }
    else if (auto x = dynamic_cast<DescriptorOrderingNode*>(n)) {
        o += "Ord{";
        for (auto d : x->orderings) {
            bison_dump(o, d);
            o += ",";
        }
        o += "}";
    }
    else if (auto x = dynamic_cast<DescriptorNode*>(n)) {
        o += "Desc" + std::to_string(int(x->type)) + "(";
        for (auto& c : x->columns)
            bison_dump_path(o, c);
        o += " asc";
        for (bool b : x->ascending)
            o += b ? "1" : "0";
        o += " lim" + std::to_string(x->limit) + ")";
    }
    else {
        o += "?" + realm::util::demangle(typeid(*n).name());
    }
}

// Runs the grammar on `q` through a parser object of our own, with the
// debug trace (if asked) going to a string. Pointer values are masked.
static void bison_run(realm::query_parser::ParserDriver& drv, const std::string& q, int debug)
{
    BR(drv, DBuf).append(q);
    BR(drv, DBuf).append("\0\0", 2);
    drv.scan_begin(drv.m_yyscanner, false);
    std::ostringstream os;
    yy::parser p(drv, drv.m_yyscanner);
    std::printf("      level %d stream %d\n", p.debug_level(), &p.debug_stream() == &std::cerr);
    p.set_debug_level(debug);
    p.set_debug_stream(os);
    int res = p();
    std::string trace = std::regex_replace(os.str(), std::regex("0x[0-9a-f]+"), "0x?");
    std::printf("      res %d err %d '%s'\n%s", res, int(BR(drv, DPErr)), BR(drv, DErr).c_str(), trace.c_str());
}

// --- parser/driver.cpp ---
// The visitors that turn the parse tree into a Query: constants decoded
// against each column type (timestamps, base64, ObjectId/UUID, numeric
// limits, typed links), comparison and string operators, lists and
// arguments (every Table::query overload, the default NoArguments), backlinks,
// subqueries, aggregates, @size/@type, sort/distinct/limit, mapped key paths,
// and the visitors' error texts. Each query prints its result, description
// and allocation hash.
// --- object-store/c_api/util.cpp ---
// The generic C API entry points on any wrapper: release, clone (a clonable
// schema and a non-clonable config, whose NotClonable lands in the last
// error), is_frozen, equals (same pointer, null, equal and unequal
// schedulers) and thread-safe references (a LogicError for a config).
#include <realm.h>
static void c_api_util_checks()
{
    std::printf("c_api util:\n");
    auto last_error = [](const char* what) {
        realm_error_t err;
        if (realm_get_last_error(&err)) {
            std::printf("  %s: error %d categories %d message \"%s\"\n", what, int(err.error), int(err.categories),
                        err.message ? err.message : "(null)");
            realm_clear_last_error();
        }
        else {
            std::printf("  %s: no error\n", what);
        }
    };
    alloc_begin();
    realm_config_t* config = realm_config_new();
    realm_schema_t* schema = realm_schema_new(nullptr, 0, nullptr);
    g_alloc_log = false;
    std::printf("  new: allocs %zu fnv %016llx\n", g_alloc_len, (unsigned long long)gw_alloc_fnv());

    alloc_begin();
    void* c2 = realm_clone(config);
    g_alloc_log = false;
    std::printf("  clone config: %s allocs %zu fnv %016llx\n", c2 ? "non-null" : "null", g_alloc_len,
                (unsigned long long)gw_alloc_fnv());
    last_error("clone config");

    alloc_begin();
    void* s2 = realm_clone(schema);
    g_alloc_log = false;
    std::printf("  clone schema: %s allocs %zu fnv %016llx\n", s2 ? "non-null" : "null", g_alloc_len,
                (unsigned long long)gw_alloc_fnv());
    last_error("clone schema");

    std::printf("  is_frozen config %d schema %d\n", int(realm_is_frozen(config)), int(realm_is_frozen(schema)));
    std::printf("  equals same %d null-a %d null-b %d both-null %d config/schema %d schema/clone %d\n",
                int(realm_equals(config, config)), int(realm_equals(nullptr, config)),
                int(realm_equals(config, nullptr)), int(realm_equals(nullptr, nullptr)),
                int(realm_equals(config, schema)), int(realm_equals(schema, s2)));

    // realm_scheduler_make_default() terminates without a registered default
    // factory (and without REALM_USE_UV); a scheduler of our own.
    static int ud1, ud2;
    auto mk = [](int* ud) {
        return realm_scheduler_new(
            ud, nullptr, [](realm_userdata_t, realm_work_queue_t*) {}, [](realm_userdata_t) { return true; },
            [](const realm_userdata_t a, const realm_userdata_t b) { return a == b; },
            [](realm_userdata_t) { return false; });
    };
    realm_scheduler_t* sch = mk(&ud1);
    realm_scheduler_t* sch_other = mk(&ud2);
    void* sch2 = realm_clone(sch);
    last_error("scheduler clone");
    std::printf("  equals scheduler/clone %d scheduler/other %d\n", int(realm_equals(sch, sch2)),
                int(realm_equals(sch, sch_other)));

    alloc_begin();
    void* tsr = realm_create_thread_safe_reference(config);
    g_alloc_log = false;
    std::printf("  tsr config: %s allocs %zu fnv %016llx\n", tsr ? "non-null" : "null", g_alloc_len,
                (unsigned long long)gw_alloc_fnv());
    last_error("tsr config");

    alloc_begin();
    realm_release(nullptr);
    realm_release(s2);
    realm_release(schema);
    realm_release(config);
    realm_release(sch2);
    realm_release(sch);
    realm_release(sch_other);
    g_alloc_log = false;
    std::printf("  release: allocs %zu fnv %016llx\n", g_alloc_len, (unsigned long long)gw_alloc_fnv());

    realm_free(nullptr);
    realm_free(std::malloc(24));
    std::printf("  free: ok\n");
}

// --- object-store/c_api/logging.cpp ---
// realm_set_log_callback's CLogger (as the default logger: messages with
// their category name and level, its type and deleter, the userdata free
// callback when it is replaced or cleared, a null free callback), clearing
// the callback, realm_set_log_level, the per-category getters/setters (the
// previous level they return), and realm_get_category_names with a zero,
// small and large buffer. Every threshold touched is restored afterwards.
static std::string g_clog;
static void c_api_logging_checks()
{
    using namespace realm::util;
    std::printf("c_api logging:\n");
    std::shared_ptr<Logger> orig = Logger::get_default_logger();
    realm_log_level_e orig_realm = realm_get_log_level_category("Realm");
    realm_log_level_e orig_storage = realm_get_log_level_category("Realm.Storage");
    realm_log_level_e orig_query = realm_get_log_level_category("Realm.Storage.Query");
    std::printf("  levels realm %d storage %d query %d\n", int(orig_realm), int(orig_storage), int(orig_query));
    static int ud1, ud2;
    realm_log_func_t cb = [](realm_userdata_t ud, const char* category, realm_log_level_e level, const char* msg) {
        g_clog += std::string(" [") + (ud == &ud1 ? "ud1" : ud == &ud2 ? "ud2" : "?") + " " + category + " " +
                  std::to_string(int(level)) + " " + msg + "]";
    };
    realm_free_userdata_func_t freef = [](realm_userdata_t ud) {
        g_clog += std::string(" free:") + (ud == &ud1 ? "ud1" : ud == &ud2 ? "ud2" : "?");
    };
    auto flush = [](const char* what) {
        std::printf("  %s:%s\n", what, g_clog.c_str());
        g_clog.clear();
    };

    alloc_begin();
    realm_set_log_callback(cb, &ud1, freef);
    g_alloc_log = false;
    std::printf("  set callback: allocs %zu fnv %016llx\n", g_alloc_len, (unsigned long long)gw_alloc_fnv());
    {
        auto& d = Logger::get_default_logger();
        std::printf("  default: %s use %ld deleter %d thresholds %s\n", typeid(*d).name(), d.use_count(),
                    std::get_deleter<std::default_delete<Logger>>(d) != nullptr, LgPeek::thresholds(*d).c_str());
        d->log(LogCategory::storage, Logger::Level::error, "storage error %1", 7);
        d->log(LogCategory::query, Logger::Level::warn, "query warn");
        d->log(LogCategory::sdk, Logger::Level::info, "sdk info");
        d->log(LogCategory::realm, Logger::Level::debug, "suppressed");
    }
    flush("logged");

    realm_set_log_level(RLM_LOG_LEVEL_TRACE);
    std::printf("  after set_log_level(trace): realm %d storage %d sdk %d thresholds %s\n",
                int(realm_get_log_level_category("Realm")), int(realm_get_log_level_category("Realm.Storage")),
                int(realm_get_log_level_category("Realm.SDK")),
                LgPeek::thresholds(*Logger::get_default_logger()).c_str());
    Logger::get_default_logger()->log(LogCategory::realm, Logger::Level::trace, "now traced");
    flush("traced");
    realm_log_level_e prev = realm_set_log_level_category("Realm.Storage", RLM_LOG_LEVEL_ERROR);
    realm_log_level_e prev2 = realm_set_log_level_category("Realm.Storage", RLM_LOG_LEVEL_OFF);
    std::printf("  set_category storage: prev %d prev2 %d now %d query %d\n", int(prev), int(prev2),
                int(realm_get_log_level_category("Realm.Storage")),
                int(realm_get_log_level_category("Realm.Storage.Query")));
    Logger::get_default_logger()->log(LogCategory::query, Logger::Level::fatal, "off");
    flush("storage off");

    // Replacing the logger frees the old userdata.
    alloc_begin();
    realm_set_log_callback(cb, &ud2, nullptr);
    g_alloc_log = false;
    std::printf("  replace callback: allocs %zu fnv %016llx\n", g_alloc_len, (unsigned long long)gw_alloc_fnv());
    flush("replaced");
    Logger::get_default_logger()->log(LogCategory::app, Logger::Level::error, "app %1 %2", "x", 2.5);
    flush("ud2 logged");
    alloc_begin();
    realm_set_log_callback(nullptr, &ud1, freef);
    g_alloc_log = false;
    std::printf("  clear callback: allocs %zu fnv %016llx\n", g_alloc_len, (unsigned long long)gw_alloc_fnv());
    flush("cleared (null free: nothing)");
    // A null userdata with a free callback: the deleter does not run.
    realm_set_log_callback(cb, nullptr, freef);
    Logger::get_default_logger()->log(LogCategory::realm, Logger::Level::error, "null ud");
    realm_set_log_callback(nullptr, nullptr, nullptr);
    flush("null userdata");
    {
        // A held reference keeps the CLogger alive past its replacement.
        realm_set_log_callback(cb, &ud1, freef);
        std::shared_ptr<Logger> held = Logger::get_default_logger();
        realm_set_log_callback(nullptr, nullptr, nullptr);
        flush("replaced while held");
        held->log(LogCategory::session, Logger::Level::fatal, "still alive");
        flush("held logged");
        held.reset();
        flush("held released");
    }

    report_terminate_full("unknown category (noexcept)", [] {
        realm_get_log_level_category("Realm.Nope");
    });
    report_terminate_full("set unknown category (noexcept)", [] {
        realm_set_log_level_category("", RLM_LOG_LEVEL_INFO);
    });

    size_t n0 = realm_get_category_names(0, nullptr);
    std::vector<const char*> names(n0 + 4, nullptr);
    size_t n3 = realm_get_category_names(3, names.data());
    std::printf("  category names: count %zu first3 %zu:", n0, n3);
    for (size_t i = 0; i < 4; ++i)
        std::printf(" %s", names[i] ? names[i] : "(null)");
    std::printf("\n");
    alloc_begin();
    size_t nall = realm_get_category_names(names.size(), names.data());
    g_alloc_log = false;
    std::printf("  all %zu allocs %zu fnv %016llx last %s tail %s\n", nall, g_alloc_len,
                (unsigned long long)gw_alloc_fnv(), names[nall - 1], names[nall] ? names[nall] : "(null)");
    std::printf("  all names:");
    for (size_t i = 0; i < nall; ++i)
        std::printf(" %s", names[i] ? names[i] : "(null)");
    std::printf("\n");

    realm_set_log_level_category("Realm.Storage.Query", orig_query);
    realm_set_log_level_category("Realm.Storage", orig_storage);
    realm_set_log_level(orig_realm);
    realm_set_log_level_category("Realm.Storage", orig_storage);
    realm_set_log_level_category("Realm.Storage.Query", orig_query);
    Logger::set_default_logger(orig);
    std::printf("  restored: realm %d storage %d query %d thresholds %s\n",
                int(realm_get_log_level_category("Realm")), int(realm_get_log_level_category("Realm.Storage")),
                int(realm_get_log_level_category("Realm.Storage.Query")), LgPeek::thresholds(*orig).c_str());
}

// --- object-store/c_api/scheduler.cpp ---
// realm_scheduler_new's CAPIScheduler: invoke with and without a notify
// callback (queued functions run by realm_scheduler_perform_work, or
// destroyed with the scheduler), is_on_thread / can_invoke with and without
// callbacks, is_same_as (same userdata, the is_same_as callback both ways,
// differing callbacks, a non-C-API scheduler), equals between wrappers,
// clone, the free callback when the last reference drops, make_default
// through a registered factory, and get_frozen.
static std::string g_sched_log;
static void c_api_scheduler_checks()
{
    using realm::util::Scheduler;
    std::printf("c_api scheduler:\n");
    g_sched_log.clear();
    static int ud1, ud2, ud3;
    static realm_work_queue_t* last_queue;
    auto sp_of = [](void* w) -> std::shared_ptr<Scheduler>& {
        return *reinterpret_cast<std::shared_ptr<Scheduler>*>(static_cast<char*>(w) + 16);
    };
    auto name = [](const void* ud) {
        return ud == &ud1 ? "ud1" : ud == &ud2 ? "ud2" : ud == &ud3 ? "ud3" : ud ? "?" : "null";
    };
    static auto s_name = name;
    realm_free_userdata_func_t freef = [](realm_userdata_t ud) {
        g_sched_log += std::string(" free:") + s_name(ud);
    };
    realm_scheduler_notify_func_t notify = [](realm_userdata_t ud, realm_work_queue_t* q) {
        g_sched_log += std::string(" notify:") + s_name(ud);
        last_queue = q;
    };
    realm_scheduler_is_on_thread_func_t on_thread = [](realm_userdata_t ud) {
        return ud == &ud1;
    };
    realm_scheduler_is_same_as_func_t same = [](const realm_userdata_t a, const realm_userdata_t b) {
        g_sched_log += std::string(" same:") + s_name(a) + "/" + s_name(b);
        return a == &ud1 || b == &ud1;
    };
    realm_scheduler_can_deliver_notifications_func_t can = [](realm_userdata_t ud) {
        return ud != &ud3;
    };
    auto flush = [](const char* what) {
        std::printf("  %s:%s\n", what, g_sched_log.c_str());
        g_sched_log.clear();
    };

    alloc_begin();
    realm_scheduler_t* a = realm_scheduler_new(&ud1, freef, notify, on_thread, same, can);
    g_alloc_log = false;
    std::printf("  new: %s allocs %zu fnv %016llx\n", a ? "non-null" : "null", g_alloc_len,
                (unsigned long long)gw_alloc_fnv());
    realm_scheduler_t* b = realm_scheduler_new(&ud2, freef, notify, on_thread, same, can);
    realm_scheduler_t* c = realm_scheduler_new(&ud3, freef, notify, on_thread, same, can);
    realm_scheduler_t* bare = realm_scheduler_new(&ud2, nullptr, nullptr, nullptr, nullptr, nullptr);
    realm_scheduler_t* bare2 = realm_scheduler_new(&ud3, nullptr, nullptr, nullptr, nullptr, nullptr);
    realm_scheduler_t* nosame = realm_scheduler_new(&ud2, freef, notify, on_thread, nullptr, can);
    realm_scheduler_t* nosame2 = realm_scheduler_new(&ud3, freef, notify, on_thread, nullptr, can);

    std::printf("  on_thread a %d b %d bare %d; can_invoke a %d c %d bare %d\n", int(sp_of(a)->is_on_thread()),
                int(sp_of(b)->is_on_thread()), int(sp_of(bare)->is_on_thread()), int(sp_of(a)->can_invoke()),
                int(sp_of(c)->can_invoke()), int(sp_of(bare)->can_invoke()));

    auto dummy = Scheduler::make_dummy();
    std::printf("  same_as a/a %d a/b %d b/c %d b/a %d bare/bare2 %d bare/bare %d nosame/nosame2 %d a/nosame %d "
                "a/dummy %d a/null %d\n",
                int(sp_of(a)->is_same_as(sp_of(a).get())), int(sp_of(a)->is_same_as(sp_of(b).get())),
                int(sp_of(b)->is_same_as(sp_of(c).get())), int(sp_of(b)->is_same_as(sp_of(a).get())),
                int(sp_of(bare)->is_same_as(sp_of(bare2).get())), int(sp_of(bare)->is_same_as(sp_of(bare).get())),
                int(sp_of(nosame)->is_same_as(sp_of(nosame2).get())),
                int(sp_of(a)->is_same_as(sp_of(nosame).get())), int(sp_of(a)->is_same_as(dummy.get())),
                int(sp_of(a)->is_same_as(nullptr)));
    flush("same_as log");

    realm_config_t* config = realm_config_new();
    std::printf("  equals a/b %d b/c %d c/b %d bare/bare2 %d a/config %d\n", int(realm_equals(a, b)),
                int(realm_equals(b, c)), int(realm_equals(c, b)), int(realm_equals(bare, bare2)),
                int(realm_equals(a, config)));
    flush("equals log");

    // invoke: queued and notified; perform_work runs the queue in order.
    alloc_begin();
    for (int i = 0; i < 3; ++i)
        sp_of(b)->invoke([i] {
            g_sched_log += " run" + std::to_string(i);
        });
    g_alloc_log = false;
    std::printf("  invoke x3: allocs %zu fnv %016llx queue %s\n", g_alloc_len, (unsigned long long)gw_alloc_fnv(),
                last_queue == reinterpret_cast<realm_work_queue_t*>(reinterpret_cast<char*>(sp_of(b).get()) + 0x38)
                    ? "in object"
                    : "elsewhere");
    flush("invoke log");
    alloc_begin();
    realm_scheduler_perform_work(last_queue);
    g_alloc_log = false;
    std::printf("  perform_work: allocs %zu fnv %016llx\n", g_alloc_len, (unsigned long long)gw_alloc_fnv());
    flush("perform_work log");
    realm_scheduler_perform_work(last_queue);
    flush("perform_work again");

    // invoke without notify: the function stays with the caller.
    {
        realm::util::UniqueFunction<void()> fn([] {
            g_sched_log += " bare-run";
        });
        sp_of(bare)->invoke(std::move(fn));
        std::printf("  bare invoke: caller keeps fn %d\n", int(bool(fn)));
        fn();
        flush("bare log");
    }

    // Pending functions are destroyed with the scheduler.
    struct Noisy {
        int n;
        Noisy(int n)
            : n(n)
        {
        }
        Noisy(Noisy&& o)
            : n(std::exchange(o.n, -1))
        {
        }
        ~Noisy()
        {
            if (n >= 0)
                g_sched_log += " dtor" + std::to_string(n);
        }
        void operator()()
        {
            g_sched_log += " noisy" + std::to_string(n);
        }
    };
    sp_of(c)->invoke(Noisy(7));
    sp_of(c)->invoke(Noisy(8));
    flush("c invoke log");

    alloc_begin();
    void* a2 = realm_clone(a);
    g_alloc_log = false;
    std::printf("  clone: %s allocs %zu fnv %016llx use_count %ld equals %d\n", a2 ? "non-null" : "null",
                g_alloc_len, (unsigned long long)gw_alloc_fnv(), sp_of(a).use_count(), int(realm_equals(a, a2)));
    flush("clone log");

    alloc_begin();
    realm_release(a);
    g_alloc_log = false;
    std::printf("  release a (clone alive): allocs %zu fnv %016llx\n", g_alloc_len,
                (unsigned long long)gw_alloc_fnv());
    flush("release a log");
    alloc_begin();
    realm_release(a2);
    g_alloc_log = false;
    std::printf("  release clone: allocs %zu fnv %016llx\n", g_alloc_len, (unsigned long long)gw_alloc_fnv());
    flush("release clone log");
    alloc_begin();
    realm_release(c);
    g_alloc_log = false;
    std::printf("  release c (2 pending): allocs %zu fnv %016llx\n", g_alloc_len,
                (unsigned long long)gw_alloc_fnv());
    flush("release c log");
    realm_release(b);
    realm_release(bare);
    realm_release(bare2);
    realm_release(nosame);
    realm_release(nosame2);
    realm_release(config);
    flush("release rest log");

    // make_default through a registered factory, then back to the platform default.
    Scheduler::set_default_factory(&Scheduler::make_dummy);
    alloc_begin();
    realm_scheduler_t* d = realm_scheduler_make_default();
    g_alloc_log = false;
    std::printf("  make_default (dummy factory): %s allocs %zu fnv %016llx on_thread %d same_as_dummy %d\n",
                d ? "non-null" : "null", g_alloc_len, (unsigned long long)gw_alloc_fnv(),
                int(sp_of(d)->is_on_thread()), int(sp_of(d)->is_same_as(dummy.get())));
    void* d2 = realm_clone(d);
    std::printf("  make_default clone equals %d\n", int(realm_equals(d, d2)));
    realm_release(d2);
    realm_release(d);
    Scheduler::set_default_factory(&Scheduler::make_platform_default);

    std::printf("  get_frozen: %s\n", realm_scheduler_get_frozen() ? "non-null" : "null");
}

// --- object-store/c_api/set.cpp ---
// realm_set_* on sets of every element type: insert/find/erase with values
// the set can and cannot hold (wrong type, null in a non-nullable set, a
// link into the wrong table, the null float/double/string/link encodings
// from_capi maps to Mixed()), get (to_capi of each type), size, clear and
// remove_all, thread-safe references (round trip, type mismatch, null),
// resolve_in a frozen realm (valid, deleted object, object not yet in that
// version), is_valid, and the two terminations (get_property, an invalid
// realm_value_t type). Allocation counts and order are hashed per call.
#include <realm/object-store/c_api/types.hpp>
static void c_api_set_checks()
{
    using namespace realm;
    using OSet = object_store::Set;
    std::printf("c_api set:\n");
    char tmpl[] = "/tmp/rcsXXXXXX";
    std::string dir = mkdtemp(tmpl);
    RealmConfig cfg;
    cfg.path = dir + "/cs.realm";
    cfg.schema = Schema{
        {"A",
         {{"id", PropertyType::Int, Property::IsPrimary{true}},
          {"ints", PropertyType::Int | PropertyType::Set},
          {"oints", PropertyType::Int | PropertyType::Set | PropertyType::Nullable},
          {"bools", PropertyType::Bool | PropertyType::Set},
          {"strs", PropertyType::String | PropertyType::Set},
          {"ostrs", PropertyType::String | PropertyType::Set | PropertyType::Nullable},
          {"bins", PropertyType::Data | PropertyType::Set},
          {"dates", PropertyType::Date | PropertyType::Set},
          {"flts", PropertyType::Float | PropertyType::Set},
          {"oflts", PropertyType::Float | PropertyType::Set | PropertyType::Nullable},
          {"dbls", PropertyType::Double | PropertyType::Set},
          {"odbls", PropertyType::Double | PropertyType::Set | PropertyType::Nullable},
          {"decs", PropertyType::Decimal | PropertyType::Set | PropertyType::Nullable},
          {"oids", PropertyType::ObjectId | PropertyType::Set},
          {"uuids", PropertyType::UUID | PropertyType::Set},
          {"links", PropertyType::Object | PropertyType::Set, "B"},
          {"mixeds", PropertyType::Mixed | PropertyType::Set | PropertyType::Nullable}}},
        {"B", {{"x", PropertyType::Int}}},
        {"C", {{"z", PropertyType::Int}}},
    };
    cfg.schema_version = 0;
    cfg.automatic_change_notifications = false;
    cfg.scheduler = util::Scheduler::make_dummy();
    auto last_error = [](const char* what) {
        realm_error_t err;
        if (realm_get_last_error(&err)) {
            std::printf("    %s: error %d \"%s\"\n", what, int(err.error), err.message ? err.message : "(null)");
            realm_clear_last_error();
        }
    };
    auto val_str = [](const realm_value_t& v) {
        char b[160];
        switch (v.type) {
            case RLM_TYPE_NULL:
                return std::string("null");
            case RLM_TYPE_INT:
                std::snprintf(b, sizeof b, "int %lld", (long long)v.integer);
                break;
            case RLM_TYPE_BOOL:
                std::snprintf(b, sizeof b, "bool %d", int(v.boolean));
                break;
            case RLM_TYPE_STRING:
                std::snprintf(b, sizeof b, "string '%.*s' %zu", int(v.string.size), v.string.data, v.string.size);
                break;
            case RLM_TYPE_BINARY: {
                std::string s = "binary " + std::to_string(v.binary.size) + " ";
                for (size_t i = 0; i < v.binary.size; ++i) {
                    std::snprintf(b, sizeof b, "%02x", v.binary.data[i]);
                    s += b;
                }
                return s;
            }
            case RLM_TYPE_TIMESTAMP:
                std::snprintf(b, sizeof b, "ts %lld %d", (long long)v.timestamp.seconds, int(v.timestamp.nanoseconds));
                break;
            case RLM_TYPE_FLOAT: {
                uint32_t bits;
                std::memcpy(&bits, &v.fnum, 4);
                std::snprintf(b, sizeof b, "float %g bits %08x", double(v.fnum), unsigned(bits));
                break;
            }
            case RLM_TYPE_DOUBLE: {
                uint64_t bits;
                std::memcpy(&bits, &v.dnum, 8);
                std::snprintf(b, sizeof b, "double %g bits %016llx", v.dnum, (unsigned long long)bits);
                break;
            }
            case RLM_TYPE_DECIMAL128:
                std::snprintf(b, sizeof b, "dec %016llx %016llx", (unsigned long long)v.decimal128.w[0],
                              (unsigned long long)v.decimal128.w[1]);
                break;
            case RLM_TYPE_OBJECT_ID: {
                std::string s = "oid ";
                for (auto c : v.object_id.bytes) {
                    std::snprintf(b, sizeof b, "%02x", c);
                    s += b;
                }
                return s;
            }
            case RLM_TYPE_LINK:
                std::snprintf(b, sizeof b, "link %u %lld", unsigned(v.link.target_table), (long long)v.link.target);
                break;
            case RLM_TYPE_UUID: {
                std::string s = "uuid ";
                for (auto c : v.uuid.bytes) {
                    std::snprintf(b, sizeof b, "%02x", c);
                    s += b;
                }
                return s;
            }
            default:
                std::snprintf(b, sizeof b, "type %d", int(v.type));
        }
        return std::string(b);
    };
    {
        auto shared = Realm::get_shared_realm(cfg);
        RealmConfig cfg2 = cfg;
        cfg2.scheduler = util::Scheduler::make_dummy();
        auto shared2 = Realm::get_shared_realm(cfg2);
        auto& group = shared->read_group();
        TableRef ta = group.get_table("class_A");
        TableRef tb = group.get_table("class_B");
        TableRef tc = group.get_table("class_C");
        shared->begin_transaction();
        std::vector<Obj> bs;
        for (int i = 0; i < 4; ++i)
            bs.push_back(tb->create_object().set("x", i));
        Obj c1 = tc->create_object();
        Obj a1 = ta->create_object_with_primary_key(1);
        Obj a2 = ta->create_object_with_primary_key(2);
        shared->commit_transaction();
        Object oa1(shared, a1), oa2(shared, a2);
        auto& os = *shared->schema().find("A");
        auto mk = [&](Object& o, const char* name) {
            return new realm_set_t{OSet(o, os.property_for_name(name))};
        };
        realm_t* r = new realm_t{shared};
        realm_t* r2 = new realm_t{shared2};
        const char* names[] = {"ints", "oints", "bools", "strs", "ostrs", "bins", "dates", "flts", "oflts",
                               "dbls", "odbls", "decs", "oids", "uuids", "links", "mixeds"};
        std::map<std::string, realm_set_t*> S;
        for (auto n : names)
            S[n] = mk(oa1, n);

        auto I = [](int64_t i) { realm_value_t v{}; v.type = RLM_TYPE_INT; v.integer = i; return v; };
        auto Bv = [](bool b) { realm_value_t v{}; v.type = RLM_TYPE_BOOL; v.boolean = b; return v; };
        auto Sv = [](const char* s) {
            realm_value_t v{};
            v.type = RLM_TYPE_STRING;
            v.string.data = s;
            v.string.size = s ? std::strlen(s) : 0;
            return v;
        };
        static const uint8_t bin[] = {0xab, 1, 2};
        auto Bin = [](const uint8_t* d, size_t n) { realm_value_t v{}; v.type = RLM_TYPE_BINARY; v.binary.data = d; v.binary.size = n; return v; };
        auto Ts = [](int64_t s, int32_t ns) { realm_value_t v{}; v.type = RLM_TYPE_TIMESTAMP; v.timestamp.seconds = s; v.timestamp.nanoseconds = ns; return v; };
        auto Fl = [](uint32_t bits) { realm_value_t v{}; v.type = RLM_TYPE_FLOAT; std::memcpy(&v.fnum, &bits, 4); return v; };
        auto Db = [](uint64_t bits) { realm_value_t v{}; v.type = RLM_TYPE_DOUBLE; std::memcpy(&v.dnum, &bits, 8); return v; };
        auto Dec = [](Decimal128 d) { realm_value_t v{}; v.type = RLM_TYPE_DECIMAL128; std::memcpy(v.decimal128.w, d.raw(), 16); return v; };
        auto Oid = [](uint8_t seed) { realm_value_t v{}; v.type = RLM_TYPE_OBJECT_ID; for (int i = 0; i < 12; ++i) v.object_id.bytes[i] = uint8_t(seed + i); return v; };
        auto Uu = [](uint8_t seed) { realm_value_t v{}; v.type = RLM_TYPE_UUID; for (int i = 0; i < 16; ++i) v.uuid.bytes[i] = uint8_t(seed * 3 + i); return v; };
        auto Lk = [](uint32_t t, int64_t k) { realm_value_t v{}; v.type = RLM_TYPE_LINK; v.link.target_table = t; v.link.target = k; return v; };
        realm_value_t nul{};
        nul.type = RLM_TYPE_NULL;
        uint32_t tbk = tb->get_key().value, tck = tc->get_key().value;

        auto ins = [&](const char* set, const char* what, realm_value_t v) {
            size_t idx = 12345;
            bool ok = true;
            alloc_begin();
            bool rc = realm_set_insert(S[set], v, &idx, &ok);
            g_alloc_log = false;
            std::printf("  insert %s %s: rc %d idx %zu inserted %d allocs %zu fnv %016llx\n", set, what, int(rc),
                        rc ? idx : 0, int(rc && ok), g_alloc_len, (unsigned long long)gw_alloc_fnv());
            last_error("insert");
        };
        auto fnd = [&](const char* set, const char* what, realm_value_t v) {
            size_t idx = 12345;
            bool ok = true;
            bool rc = realm_set_find(S[set], v, &idx, &ok);
            std::printf("  find %s %s: rc %d idx %zd found %d\n", set, what, int(rc), rc ? ssize_t(idx) : 0,
                        int(rc && ok));
            last_error("find");
            rc = realm_set_find(S[set], v, nullptr, nullptr);
            std::printf("    no outs: rc %d\n", int(rc));
        };
        auto era = [&](const char* set, const char* what, realm_value_t v) {
            bool ok = true;
            alloc_begin();
            bool rc = realm_set_erase(S[set], v, &ok);
            g_alloc_log = false;
            std::printf("  erase %s %s: rc %d erased %d allocs %zu fnv %016llx\n", set, what, int(rc), int(rc && ok),
                        g_alloc_len, (unsigned long long)gw_alloc_fnv());
            last_error("erase");
        };
        auto dump = [&](const char* set) {
            size_t n = 0;
            bool rc = realm_set_size(S[set], &n);
            std::string s;
            for (size_t i = 0; rc && i < n; ++i) {
                realm_value_t v;
                if (realm_set_get(S[set], i, &v))
                    s += " [" + val_str(v) + "]";
                else
                    s += " [err]";
            }
            std::printf("  %s: size rc %d n %zu%s\n", set, int(rc), n, s.c_str());
            last_error("dump");
        };

        // Outside a write transaction.
        ins("ints", "no txn", I(1));
        shared->begin_transaction();
        ins("ints", "7", I(7));
        ins("ints", "-3", I(-3));
        ins("ints", "7 again", I(7));
        ins("ints", "null", nul);
        ins("ints", "string", Sv("x"));
        ins("ints", "bool", Bv(true));
        ins("oints", "null", nul);
        ins("oints", "5", I(5));
        ins("bools", "true", Bv(true));
        ins("bools", "false", Bv(false));
        ins("bools", "int", I(1));
        ins("strs", "abc", Sv("abc"));
        ins("strs", "empty", Sv(""));
        ins("strs", "null data", Sv(nullptr));
        ins("ostrs", "null data", Sv(nullptr));
        ins("ostrs", "q", Sv("q"));
        ins("bins", "bin", Bin(bin, 3));
        ins("bins", "null data", Bin(nullptr, 0));
        ins("dates", "ts", Ts(1700000000, 123));
        ins("dates", "neg", Ts(-5, -7));
        ins("flts", "1.5", Fl(0x3fc00000));
        ins("flts", "null bits", Fl(0x7fc000aa));
        ins("flts", "other nan", Fl(0x7fc000ab));
        ins("oflts", "null bits", Fl(0x7fc000aa));
        ins("oflts", "2", Fl(0x40000000));
        ins("dbls", "0.25", Db(0x3fd0000000000000ull));
        ins("dbls", "null bits", Db(0x7ff80000000000aaull));
        ins("odbls", "null bits", Db(0x7ff80000000000aaull));
        ins("odbls", "-1", Db(0xbff0000000000000ull));
        ins("decs", "1.25", Dec(Decimal128("1.25")));
        ins("decs", "null", Dec(Decimal128(realm::null())));
        ins("decs", "int", I(4));
        ins("oids", "a", Oid(1));
        ins("oids", "b", Oid(100));
        ins("uuids", "a", Uu(1));
        ins("uuids", "float", Fl(0x3f800000));
        ins("links", "b2", Lk(tbk, bs[2].get_key().value));
        ins("links", "b0", Lk(tbk, bs[0].get_key().value));
        ins("links", "c1 wrong table", Lk(tck, c1.get_key().value));
        ins("links", "null table", Lk(0x7fffffff, 3));
        ins("links", "null key", Lk(tbk, -1));
        ins("links", "int", I(3));
        ins("mixeds", "int", I(9));
        ins("mixeds", "string", Sv("m"));
        ins("mixeds", "null", nul);
        ins("mixeds", "link", Lk(tck, c1.get_key().value));
        ins("mixeds", "double", Db(0x4000000000000000ull));
        ins("mixeds", "uuid", Uu(7));
        shared->commit_transaction();

        for (auto n : names)
            dump(n);

        fnd("ints", "7", I(7));
        fnd("ints", "8", I(8));
        fnd("ints", "null", nul);
        fnd("ints", "string", Sv("7"));
        fnd("oints", "null", nul);
        fnd("strs", "abc", Sv("abc"));
        fnd("flts", "null bits", Fl(0x7fc000aa));
        fnd("links", "b2", Lk(tbk, bs[2].get_key().value));
        fnd("links", "wrong table", Lk(tck, c1.get_key().value));
        fnd("mixeds", "link", Lk(tck, c1.get_key().value));
        fnd("mixeds", "absent", Bv(false));

        shared->begin_transaction();
        era("ints", "-3", I(-3));
        era("ints", "-3 again", I(-3));
        era("ints", "null", nul);
        era("ints", "string", Sv("q"));
        era("oints", "null", nul);
        era("links", "wrong table", Lk(tck, c1.get_key().value));
        era("links", "b0", Lk(tbk, bs[0].get_key().value));
        era("mixeds", "null", nul);
        dump("ints");
        dump("mixeds");

        {
            realm_value_t v;
            bool rc = realm_set_get(S["ints"], 99, &v);
            std::printf("  get out of range: rc %d\n", int(rc));
            last_error("get");
            rc = realm_set_get(S["ints"], 0, nullptr);
            std::printf("  get no out: rc %d\n", int(rc));
            size_t n = 0;
            rc = realm_set_size(S["ints"], nullptr);
            std::printf("  size no out: rc %d %zu\n", int(rc), n);
        }

        alloc_begin();
        bool rc = realm_set_clear(S["oints"]);
        g_alloc_log = false;
        std::printf("  clear oints: rc %d allocs %zu fnv %016llx\n", int(rc), g_alloc_len,
                    (unsigned long long)gw_alloc_fnv());
        rc = realm_set_remove_all(S["links"]);
        std::printf("  remove_all links: rc %d B count %zu\n", int(rc), tb->size());
        rc = realm_set_remove_all(S["strs"]);
        std::printf("  remove_all strs: rc %d\n", int(rc));
        shared->commit_transaction();
        dump("oints");
        dump("links");
        dump("strs");
        rc = realm_set_clear(S["ints"]);
        std::printf("  clear outside txn: rc %d\n", int(rc));
        last_error("clear");
        rc = realm_set_remove_all(S["ints"]);
        std::printf("  remove_all outside txn: rc %d\n", int(rc));
        last_error("remove_all");

        // Thread-safe references.
        alloc_begin();
        auto* tsr = realm_create_thread_safe_reference(S["ints"]);
        realm_set_t* back = realm_set_from_thread_safe_reference(r2, tsr);
        g_alloc_log = false;
        std::printf("  tsr round trip: %s allocs %zu fnv %016llx\n", back ? "non-null" : "null", g_alloc_len,
                    (unsigned long long)gw_alloc_fnv());
        last_error("tsr");
        if (back) {
            dump("ints");
            std::swap(S["ints"], back);
            dump("ints");
            std::swap(S["ints"], back);
            std::printf("  equals orig/back %d\n", int(realm_equals(S["ints"], back)));
            realm_release(back);
        }
        realm_release(tsr);
        auto* rtsr = realm_create_thread_safe_reference(r);
        last_error("realm tsr");
        realm_set_t* bad = realm_set_from_thread_safe_reference(r2, rtsr);
        std::printf("  tsr of a realm: %s\n", bad ? "non-null" : "null");
        last_error("tsr mismatch");
        bad = realm_set_from_thread_safe_reference(r2, nullptr);
        std::printf("  null tsr: %s\n", bad ? "non-null" : "null");
        last_error("null tsr");
        if (rtsr)
            realm_release(rtsr);

        // resolve_in a frozen realm.
        realm_t* fr = new realm_t{shared->freeze()};
        realm_set_t* out = reinterpret_cast<realm_set_t*>(0x1);
        alloc_begin();
        rc = realm_set_resolve_in(S["mixeds"], fr, &out);
        g_alloc_log = false;
        std::printf("  resolve_in: rc %d %s allocs %zu fnv %016llx\n", int(rc), out ? "non-null" : "null",
                    g_alloc_len, (unsigned long long)gw_alloc_fnv());
        last_error("resolve_in");
        if (out) {
            std::printf("    frozen %d valid %d\n", int(realm_is_frozen(out)), int(realm_set_is_valid(out)));
            std::swap(S["mixeds"], out);
            dump("mixeds");
            std::swap(S["mixeds"], out);
            realm_release(out);
        }
        shared->begin_transaction();
        Obj a3 = ta->create_object_with_primary_key(3);
        shared->commit_transaction();
        Object oa3(shared, a3);
        realm_set_t* s3 = mk(oa3, "ints");
        out = reinterpret_cast<realm_set_t*>(0x1);
        rc = realm_set_resolve_in(s3, fr, &out);
        std::printf("  resolve_in newer object: rc %d %s\n", int(rc), out ? "non-null" : "null");
        last_error("resolve_in newer");
        {
            // A frozen realm of an empty file, whose group lacks the set's
            // table: freeze throws, resolve_in reports null.
            RealmConfig ocfg;
            ocfg.path = dir + "/other.realm";
            ocfg.schema = Schema{};
            ocfg.schema_version = 0;
            ocfg.automatic_change_notifications = false;
            ocfg.scheduler = util::Scheduler::make_dummy();
            auto other = Realm::get_shared_realm(ocfg);
            realm_t* ofr = new realm_t{other->freeze()};
            out = reinterpret_cast<realm_set_t*>(0x1);
            rc = realm_set_resolve_in(S["links"], ofr, &out);
            std::printf("  resolve_in other file: rc %d %s\n", int(rc),
                        out == reinterpret_cast<realm_set_t*>(0x1) ? "untouched" : out ? "non-null" : "null");
            last_error("resolve_in other file");
            realm_release(ofr);
        }
        realm_set_t* s2 = mk(oa2, "ints");
        shared->begin_transaction();
        a2.remove();
        shared->commit_transaction();
        std::printf("  is_valid null %d live %d deleted %d\n", int(realm_set_is_valid(nullptr)),
                    int(realm_set_is_valid(S["ints"])), int(realm_set_is_valid(s2)));
        realm_t* fr2 = new realm_t{shared->freeze()};
        out = reinterpret_cast<realm_set_t*>(0x1);
        rc = realm_set_resolve_in(s2, fr2, &out);
        std::printf("  resolve_in deleted: rc %d %s\n", int(rc), out ? "non-null" : "null");
        last_error("resolve_in deleted");
        size_t n = 7;
        rc = realm_set_size(s2, &n);
        std::printf("  size deleted: rc %d n %zu\n", int(rc), n);
        last_error("size deleted");
        realm_value_t gv;
        rc = realm_set_get(s2, 0, &gv);
        std::printf("  get deleted: rc %d\n", int(rc));
        last_error("get deleted");
        size_t fi = 9;
        bool ff = true;
        rc = realm_set_find(s2, I(1), &fi, &ff);
        std::printf("  find deleted: rc %d\n", int(rc));
        last_error("find deleted");
        shared->begin_transaction();
        ins("ints", "into s2 slot", I(1));
        std::swap(S["ints"], s2);
        ins("ints", "deleted", I(1));
        era("ints", "deleted", I(1));
        std::swap(S["ints"], s2);
        shared->cancel_transaction();

        realm_release(s3);
        realm_release(s2);
        realm_release(fr);
        realm_release(fr2);
        for (auto& kv : S)
            realm_release(kv.second);
        realm_release(r);
        realm_release(r2);
    }
    report_terminate_full("get_property", [] { realm_set_get_property(nullptr, nullptr); });
    report_terminate_full("invalid value type", [] {
        realm_value_t v{};
        v.type = realm_value_type_e(14);
        realm_set_insert(reinterpret_cast<realm_set_t*>(16), v, nullptr, nullptr);
    });
    std::string cmd = "rm -rf " + dir;
    (void)std::system(cmd.c_str());
}

// ---- unit 139: object-store/c_api/error.cpp ----
#include <realm/object-store/c_api/error.hpp>

struct CeCustom : std::exception {
    const char* what() const noexcept override
    {
        return "custom std::exception subclass with a long message";
    }
};

static int g_ce_uce_token;

static std::string ce_err_str(const realm_error_t& e)
{
    char buf[128];
    std::snprintf(buf, sizeof buf, "error %d categories %d uce %s ", int(e.error), int(e.categories),
                  e.user_code_error == nullptr ? "null" : e.user_code_error == &g_ce_uce_token ? "token" : "other");
    std::string s = buf;
    s += "msg '";
    s += e.message ? e.message : "(null)";
    s += "' path ";
    s += e.path ? std::string("'") + e.path + "'" : std::string("(null)");
    return s;
}

static void ce_dump(const char* name, bool ret)
{
    realm_error_t e{};
    bool has = realm_get_last_error(&e);
    std::printf("  %s: ret %d has %d %s\n", name, int(ret), int(has), has ? ce_err_str(e).c_str() : "");
}

static void c_api_error_checks()
{
    std::printf("c_api error:\n");
    using realm::c_api::ErrorStorage;
    realm_clear_last_error();
    realm_error_t none{};
    bool i1 = realm_get_last_error(&none);
    bool i2 = realm_clear_last_error();
    bool i3 = realm_get_last_error(nullptr);
    std::printf("  initial: get %d clear %d get(null) %d async %p\n", int(i1), int(i2), int(i3),
                (void*)realm_get_last_error_as_async_error());

    ce_dump("no throw", realm_wrap_exceptions([] {}));
    ce_dump("realm LogicError", realm_wrap_exceptions([] {
                throw realm::LogicError(realm::ErrorCodes::IllegalOperation, "illegal operation here");
            }));
    ce_dump("realm InvalidArgument", realm_wrap_exceptions([] {
                throw realm::InvalidArgument("bad arg");
            }));
    ce_dump("std invalid_argument", realm_wrap_exceptions([] {
                throw std::invalid_argument("std invalid argument");
            }));
    ce_dump("std out_of_range", realm_wrap_exceptions([] {
                throw std::out_of_range("std out of range, long enough to allocate");
            }));
    ce_dump("std logic_error", realm_wrap_exceptions([] {
                throw std::logic_error("std logic");
            }));
    ce_dump("std runtime_error", realm_wrap_exceptions([] {
                throw std::runtime_error("std runtime");
            }));
    ce_dump("std range_error", realm_wrap_exceptions([] {
                throw std::range_error("std range (runtime_error)");
            }));
    ce_dump("std bad_alloc", realm_wrap_exceptions([] {
                throw std::bad_alloc();
            }));
    ce_dump("std exception subclass", realm_wrap_exceptions([] {
                throw CeCustom();
            }));
    ce_dump("std bad_cast", realm_wrap_exceptions([] {
                throw std::bad_cast();
            }));
    ce_dump("int", realm_wrap_exceptions([] {
                throw 42;
            }));
    ce_dump("CallbackFailed", realm_wrap_exceptions([] {
                throw realm::c_api::CallbackFailed(&g_ce_uce_token);
            }));
    {
        realm_error_t e{};
        realm_get_last_error(&e);
        std::printf("  CallbackFailed uce is token %d\n", int(e.user_code_error == &g_ce_uce_token));
    }
    ce_dump("FileAccessError", realm_wrap_exceptions([] {
                throw realm::FileAccessError(realm::ErrorCodes::FileNotFound, "no such file",
                                             "/some/where/missing.realm", 2);
            }));
    ce_dump("PermissionDenied (file access)", realm_wrap_exceptions([] {
                throw realm::FileAccessError(realm::ErrorCodes::PermissionDenied, "denied", "p", 13);
            }));
    // a later non-file error keeps the old path buffer but resets path to null
    ce_dump("after file error, LogicError", realm_wrap_exceptions([] {
                throw realm::LogicError(realm::ErrorCodes::NotSupported, "x");
            }));
    bool c1 = realm_clear_last_error();
    bool c2 = realm_clear_last_error();
    std::printf("  clear: %d then %d\n", int(c1), int(c2));

    // message buffer reuse: a long then a short then a long message
    alloc_begin();
    realm_wrap_exceptions([] {
        throw std::runtime_error("a fairly long first message that needs a heap buffer");
    });
    realm_wrap_exceptions([] {
        throw std::runtime_error("short");
    });
    realm_wrap_exceptions([] {
        throw std::runtime_error("an even longer second message that needs a bigger heap buffer than before");
    });
    g_alloc_log = false;
    std::printf("  reuse allocs %zu fnv %016llx\n", g_alloc_len, (unsigned long long)gw_alloc_fnv());
    ce_dump("reuse last", true);

    // user code error slot
    realm_register_user_code_callback_error(&g_ce_uce_token);
    void* got = ErrorStorage::get_thread_local()->get_and_clear_user_code_error();
    // (evaluated in order: separate statements)
    void* got2 = ErrorStorage::get_thread_local()->get_and_clear_user_code_error();
    std::printf("  user code error: %d %p\n", int(got == &g_ce_uce_token), got2);

    // async errors
    realm_wrap_exceptions([] {
        throw realm::FileAccessError(realm::ErrorCodes::FileNotFound, "async message long enough for heap",
                                     "/a/path", 2);
    });
    alloc_begin();
    realm_async_error_t* a1 = realm_get_last_error_as_async_error();
    g_alloc_log = false;
    std::printf("  async new allocs %zu fnv %016llx\n", g_alloc_len, (unsigned long long)gw_alloc_fnv());
    realm_error_t ae{};
    bool ag = realm_get_async_error(a1, &ae);
    realm_error_t tls{};
    realm_get_last_error(&tls);
    std::printf("  async get %d %s msg-own %d path-aliases-tls %d\n", int(ag), ce_err_str(ae).c_str(),
                int(ae.message != tls.message), int(ae.path == tls.path));
    bool n1 = realm_get_async_error(a1, nullptr);
    bool n2 = realm_get_async_error(nullptr, &ae);
    std::printf("  async get(null out) %d get(null) %d\n", int(n1), int(n2));
    alloc_begin();
    auto a2 = static_cast<realm_async_error_t*>(realm_clone(a1));
    g_alloc_log = false;
    std::printf("  async clone allocs %zu fnv %016llx\n", g_alloc_len, (unsigned long long)gw_alloc_fnv());
    std::printf("  async clone equals %d\n", int(realm_equals(a1, a2)));
    realm_wrap_exceptions([] {
        throw realm::FileAccessError(realm::ErrorCodes::FileNotFound, "async message long enough for heap",
                                     "/other/path", 2);
    });
    realm_async_error_t* a3 = realm_get_last_error_as_async_error();
    std::printf("  same code+message, other path equals %d\n", int(realm_equals(a1, a3)));
    realm_wrap_exceptions([] {
        throw realm::FileAccessError(realm::ErrorCodes::PermissionDenied, "async message long enough for heap",
                                     "/a/path", 2);
    });
    realm_async_error_t* a4 = realm_get_last_error_as_async_error();
    realm_wrap_exceptions([] {
        throw realm::FileAccessError(realm::ErrorCodes::FileNotFound, "different message", "/a/path", 2);
    });
    realm_async_error_t* a5 = realm_get_last_error_as_async_error();
    std::printf("  other code equals %d other message equals %d\n", int(realm_equals(a1, a4)),
                int(realm_equals(a1, a5)));
    realm_wrap_exceptions([] {
        throw realm::FileAccessError(realm::ErrorCodes::FileNotFound, "async message long enough for HEAP",
                                     "/a/path", 2);
    });
    realm_async_error_t* a6 = realm_get_last_error_as_async_error();
    std::printf("  same-length other message equals %d\n", int(realm_equals(a1, a6)));
    realm_release(a6);
    realm_clear_last_error();
    std::printf("  async after clear %p\n", (void*)realm_get_last_error_as_async_error());
    alloc_begin();
    realm_release(a1);
    realm_release(a2);
    realm_release(a3);
    realm_release(a4);
    realm_release(a5);
    g_alloc_log = false;
    std::printf("  async release allocs %zu fnv %016llx\n", g_alloc_len, (unsigned long long)gw_alloc_fnv());

    // ErrorStorage members directly
    {
        auto ep = std::make_exception_ptr(
            realm::FileAccessError(realm::ErrorCodes::FileNotFound, "direct storage message, long", "/d/p", 2));
        alloc_begin();
        ErrorStorage s1(ep);
        ErrorStorage s2(s1);
        ErrorStorage s3(std::move(s2));
        ErrorStorage s4(std::exception_ptr{});
        g_alloc_log = false;
        std::printf("  storage ctors allocs %zu fnv %016llx\n", g_alloc_len, (unsigned long long)gw_alloc_fnv());
        realm_error_t e1{}, e2{}, e3{}, e4{};
        bool g1 = s1.get_as_realm_error_t(&e1);
        std::printf("  s1 %d %s\n", int(g1), ce_err_str(e1).c_str());
        std::printf("  s2 moved-from has %d get %d\n", int(s2.has_error()), int(s2.get_as_realm_error_t(&e2)));
        bool g3 = s3.get_as_realm_error_t(&e3);
        std::printf("  s3 %d %s path-aliases-s1 %d msg-own %d\n", int(g3), ce_err_str(e3).c_str(),
                    int(e3.path == e1.path), int(e3.message != e1.message));
        std::printf("  s4 has %d get %d\n", int(s4.has_error()), int(s4.get_as_realm_error_t(&e4)));
        std::printf("  eq s1 s3 %d s1 s4 %d s4 s2 %d s1 s1 %d\n", int(s1 == s3), int(s1 == s4), int(s4 == s2),
                    int(s1 == s1));
        alloc_begin();
        s4 = s1;
        s2 = std::move(s3);
        s1 = s1;
        g_alloc_log = false;
        std::printf("  storage assigns allocs %zu fnv %016llx\n", g_alloc_len, (unsigned long long)gw_alloc_fnv());
        bool g4 = s4.get_as_realm_error_t(&e4);
        std::printf("  s4 %d %s path-aliases-s1 %d\n", int(g4), ce_err_str(e4).c_str(), int(e4.path == e1.path));
        bool g2 = s2.get_as_realm_error_t(&e2);
        std::printf("  s2 %d %s s3 has %d\n", int(g2), ce_err_str(e2).c_str(), int(s3.has_error()));
        g1 = s1.get_as_realm_error_t(&e1);
        std::printf("  s1 self %d %s\n", int(g1), ce_err_str(e1).c_str());
        s2 = std::move(s2);
        std::printf("  s2 self-move has %d msg '%s'\n", int(s2.has_error()),
                    s2.get_as_realm_error_t(&e2) ? e2.message : "-");
        s1.assign(std::make_exception_ptr(std::runtime_error("short")));
        g1 = s1.get_as_realm_error_t(&e1);
        std::printf("  s1 reassigned %d %s\n", int(g1), ce_err_str(e1).c_str());
        s1.assign(std::exception_ptr{});
        bool h1 = s1.has_error();
        std::printf("  s1 assign null has %d clear %d\n", int(h1), int(s1.clear()));
        s1.set_user_code_error(&g_ce_uce_token);
        void* u1 = s1.get_and_clear_user_code_error();
        void* u2 = s1.get_and_clear_user_code_error();
        std::printf("  s1 uce %d then %p\n", int(u1 == &g_ce_uce_token), u2);
        alloc_begin();
    }
    g_alloc_log = false;
    std::printf("  storage dtors allocs %zu fnv %016llx\n", g_alloc_len, (unsigned long long)gw_alloc_fnv());

    // set_last_exception directly, and a thread with its own slot
    realm::c_api::set_last_exception(std::make_exception_ptr(std::logic_error("set directly")));
    ce_dump("set_last_exception", true);
    std::string tmsg;
    alloc_begin();
    std::thread t([&] {
        realm_error_t te{};
        tmsg = std::to_string(int(realm_get_last_error(&te)));
        realm_wrap_exceptions([] {
            throw std::runtime_error("thread message that is long enough for the heap");
        });
        realm_get_last_error(&te);
        tmsg += std::string(" ") + te.message;
    });
    t.join();
    g_alloc_log = false;
    std::printf("  thread: %s (allocs %zu)\n", tmsg.c_str(), g_alloc_len);
    ce_dump("main after thread", true);
    realm_clear_last_error();
}

static void driver_checks()
{
    using namespace realm;
    using namespace realm::query_parser;
    std::printf("driver:\n");
    Group g;
    TableRef t, u;
    ColKey ci, cs, cd, cf, cb, cts, cbin, coid, cuu, cdec, cm, cu, clu, cli, cls, cds, cdm, cux;
    gr_try("schema", [&] {
        u = g.add_table("class_U");
        cux = u->add_column(type_Int, "x");
        t = g.add_table("class_T");
        ci = t->add_column(type_Int, "i");
        cs = t->add_column(type_String, "s", true);
        cd = t->add_column(type_Double, "d");
        cf = t->add_column(type_Float, "f", true);
        cb = t->add_column(type_Bool, "b", true);
        cts = t->add_column(type_Timestamp, "ts", true);
        cbin = t->add_column(type_Binary, "bin", true);
        coid = t->add_column(type_ObjectId, "oid", true);
        cuu = t->add_column(type_UUID, "uu", true);
        cdec = t->add_column(type_Decimal, "dec", true);
        cm = t->add_column(type_Mixed, "m", true);
        cu = t->add_column(*u, "u");
        clu = t->add_column_list(*u, "lu");
        cli = t->add_column_list(type_Int, "li");
        cls = t->add_column_list(type_String, "ls", true);
        cds = t->add_column_dictionary(type_String, "ds", true);
        cdm = t->add_column_dictionary(type_Mixed, "dm", true);
        for (int i = 0; i < 6; ++i)
            u->create_object(ObjKey(i)).set(cux, int64_t(i * 3));
        const char* names[] = {"alpha", "Beta", "gamma", "delta epsilon", "", "a string longer than sixteen"};
        for (int i = 0; i < 12; ++i) {
            auto o = t->create_object(ObjKey(100 + i));
            o.set(ci, int64_t(i - 4));
            if (i % 5)
                o.set(cs, StringData(names[i % 6]));
            o.set(cd, i * 1.25 - 3);
            if (i % 3)
                o.set(cf, float(i) / 4);
            if (i % 4)
                o.set(cb, i % 2 == 0);
            if (i % 2)
                o.set(cts, Timestamp(1600000000 + i * 86400, i * 1000));
            if (i % 3 == 0)
                o.set(cbin, BinaryData("hello", 5));
            if (i % 4 == 1)
                o.set(coid, ObjectId("5f0f3ebd2d5e5a0e1c3e7a4b"));
            if (i % 4 == 2)
                o.set(cuu, UUID("3b241101-e2bb-4255-8caf-4136c566a962"));
            if (i % 2 == 0)
                o.set(cdec, Decimal128(i * 7));
            if (i % 3 == 0)
                o.set(cm, Mixed(int64_t(i)));
            else if (i % 3 == 1)
                o.set(cm, Mixed(StringData(names[i % 6])));
            if (i % 2)
                o.set(cu, ObjKey(i % 6));
            auto ll = o.get_linklist(clu);
            for (int k = 0; k < i % 4; ++k)
                ll.add(ObjKey((i + k) % 6));
            auto li = o.get_list<Int>(cli);
            for (int k = 0; k < i % 5; ++k)
                li.add(int64_t(k * i));
            auto ls = o.get_list<String>(cls);
            if (i % 3 == 1)
                ls.add(StringData(names[i % 6]));
            auto ds = o.get_dictionary(cds);
            if (i % 2)
                ds.insert("k", StringData(names[(i + 1) % 6]));
            auto dm = o.get_dictionary(cdm);
            if (i % 3 == 2) {
                dm.insert("n", Mixed(int64_t(i)));
                dm.insert("s", Mixed(StringData("str")));
            }
        }
    });
    for (const char* q : {"FALSEPREDICATE", "TRUEPREDICATE && i > 0", "NOT FALSEPREDICATE || i < 0",
                          "i == -4", "i > 2 && i <= 6", "i BETWEEN {-1, 3}", "i IN {1, 2, 99}", "i != NULL",
                          "i + 2 > d * 2", "i == 0x10", "i == 1.0", "i == 9223372036854775807",
                          "i == 99999999999999999999", "i == 'str'", "d > 1.5e0", "d == inf", "d < -infinity",
                          "d == nan", "f > 0.75", "f == NULL", "b == true", "b == FALSE", "b == nil",
                          "s == 'alpha'", "s ==[c] 'beta'", "s BEGINSWITH 'a'", "s ENDSWITH[c] 'A'",
                          "s CONTAINS 'ta'", "s LIKE 'g?mm*'", "s LIKE[c] '*SIXTEEN'", "s == NULL", "s != ''",
                          "s IN {'alpha', 'gamma'}", "s == 5", "s.@size > 4", "s.@size == 0",
                          "ts > T1600200000:0", "ts == 2020-09-14@12:26:40:5000", "ts < 2020-09-20T00:00:00",
                          "ts == NULL", "ts == 2020-13-40@00:00:00", "ts > 1600000000",
                          "bin == B64\"aGVsbG8=\"", "bin == bin('hello')", "bin.@size == 5", "bin BEGINSWITH 'he'",
                          "bin == B64\"!!\"", "oid == oid(5f0f3ebd2d5e5a0e1c3e7a4b)", "oid == NULL",
                          "oid == 'x'", "uu == uuid(3b241101-e2bb-4255-8caf-4136c566a962)", "uu != NULL",
                          "dec > 20", "dec == 14.0", "dec < -1E10", "dec == NULL", "m == 3", "m == 'gamma'",
                          "m.@type == 'string'", "m.@type == 'numeric'", "m.@type IN {'int', 'null'}",
                          "m == oid(5f0f3ebd2d5e5a0e1c3e7a4b)", "m == O0", "m == L0:1", "m.@size == 0",
                          "u.x > 3", "u == NULL", "u == O3", "u.@count == 1",
                          "lu.x == 6", "ALL lu.x > 2", "NONE lu.x == 0", "lu.@count > 1", "lu.@size == 0",
                          "lu.@max.x > 10", "lu.@min.x == 0", "lu.@sum.x > 5", "lu.@avg.x >= 4.5",
                          "li.@max > 10", "li.@sum == 0", "li.@avg > 3", "li[0] == 0", "li[LAST] > 5",
                          "li[FIRST] == 0", "li[SIZE] == 3", "ANY li == 6", "li == ALL {}", "li IN {0, 3}",
                          "ls ==[c] 'BETA'", "ls.@size == 1", "ds['k'] == 'gamma'", "ds.@keys == 'k'",
                          "ds.@values == 'alpha'", "ds.@size == 1", "dm.n > 5", "dm['s'] == 'str'",
                          "dm.@keys == 'n'", "dm.@type == 'dictionary'", "@links.class_T.u.i > 0",
                          "@links.class_T.lu.@count > 1", "u.@links.class_T.u.@count > 0", "@links.@count == 0",
                          "SUBQUERY(lu, $x, $x.x > 6).@count > 0", "SUBQUERY(lu, $x, $x.x > 6 && $x.x < 12).@size == 1",
                          "TRUEPREDICATE SORT(d DESC) LIMIT(3)", "i > 0 SORT(s ASC, d DESC) DISTINCT(s)",
                          "TRUEPREDICATE DISTINCT(u.x) SORT(i DESC)", "TRUEPREDICATE LIMIT(0)",
                          "TRUEPREDICATE SORT(lu.x ASC)", "TRUEPREDICATE SORT(nope ASC)", "nope == 1",
                          "i.x == 1", "s.@values == 'a'", "lu.@max.nope > 1", "lu.@sum.s > 1", "i.@sum > 1",
                          "li[0][1] == 1", "u[0] == 1", "@links.class_X.u.@count > 0", "@links.class_T.nope.i > 0",
                          "SUBQUERY(i, $x, $x == 1).@count > 0", "SUBQUERY(lu, $x, $y.x > 1).@count > 0",
                          "i == $0", "i == ANY $0", "ls == $1", "s ==[c] 5", "i LIKE 'x'", "b > true",
                          "lu.x == 'a'", "u == 'str'", "ts == 'str'", "oid > oid(5f0f3ebd2d5e5a0e1c3e7a4b)",
                          "i == i", "1 == 1", "'a' == s", "d * 2 > 'x'", "i BETWEEN {1}", "ls BETWEEN {1, 2}"})
        qe_parse(t, q);

    auto run = [&](const char* label, auto&& make) {
        alloc_begin();
        try {
            Query q = make();
            g_alloc_log = false;
            qe_run(q, label);
        }
        catch (const std::exception& e) {
            g_alloc_log = false;
            std::printf("  %s: %s what \"%s\" allocs %zu fnv %016llx\n", label, typeid(e).name(), e.what(),
                        g_alloc_len, (unsigned long long)gw_alloc_fnv());
        }
    };
    using Args = std::vector<mpark::variant<Mixed, std::vector<Mixed>>>;
    run("mixed args", [&] {
        std::vector<Mixed> a{Mixed(int64_t(2)), Mixed(StringData("gamma")), Mixed(1.5), Mixed()};
        return t->query("i > $0 && (s == $1 || d > $2 || s == $3)", a);
    });
    run("mixed args types", [&] {
        std::vector<Mixed> a{Mixed(Timestamp(1600200000, 0)), Mixed(ObjectId("5f0f3ebd2d5e5a0e1c3e7a4b")),
                             Mixed(UUID("3b241101-e2bb-4255-8caf-4136c566a962")), Mixed(Decimal128(14)),
                             Mixed(BinaryData("hello", 5)), Mixed(ObjKey(3)), Mixed(ObjLink(u->get_key(), ObjKey(1))),
                             Mixed(true), Mixed(0.5f)};
        return t->query("ts > $0 || oid == $1 || uu == $2 || dec == $3 || bin == $4 || u == $5 || m == $6 || "
                        "b == $7 || f == $8",
                        a);
    });
    run("list args", [&] {
        Args a{Mixed(int64_t(1)), std::vector<Mixed>{Mixed(int64_t(-4)), Mixed(int64_t(3)), Mixed()},
               std::vector<Mixed>{}};
        return t->query("i > $0 && i IN $1 || li == ANY $1 || i IN $2", a);
    });
    run("list arg scalar op", [&] {
        Args a{std::vector<Mixed>{Mixed(int64_t(1)), Mixed(int64_t(2))}};
        return t->query("i == $0", a);
    });
    run("arg out of range", [&] {
        std::vector<Mixed> a{Mixed(int64_t(1))};
        return t->query("i == $3", a);
    });
    run("arg wrong type", [&] {
        std::vector<Mixed> a{Mixed(StringData("x"))};
        return t->query("i > $0", a);
    });
    run("arg key path", [&] {
        std::vector<Mixed> a{Mixed(StringData("x")), Mixed(int64_t(1))};
        return t->query("li[$1] > 0 && s != $0", a);
    });
    run("no arguments", [&] {
        NoArguments na;
        return t->query("i == $0", na, KeyPathMapping());
    });
    run("no arguments plain", [&] {
        NoArguments na;
        return t->query("i > 0 && s != NULL", na, KeyPathMapping());
    });
    run("mapping", [&] {
        KeyPathMapping k;
        k.add_mapping(t, "number", "i");
        k.add_mapping(t, "an_alias_that_is_long_enough_to_allocate", "s");
        k.add_mapping(u, "ex", "x");
        k.add_mapping(t, "link", "u");
        std::vector<Mixed> a;
        return t->query("number > 1 && an_alias_that_is_long_enough_to_allocate != NULL || link.ex > 3", a, k);
    });
    run("mapping backlink", [&] {
        KeyPathMapping k;
        k.add_table_mapping(t, "T");
        k.add_mapping(u, "parents", "@links.class_T.u");
        std::vector<Mixed> a;
        return u->query("@links.T.u.@count > 0 || parents.i > 2", a, k);
    });
    run("mapping args", [&] {
        KeyPathMapping k;
        k.add_mapping(t, "number", "i");
        Args a{Mixed(int64_t(0))};
        return t->query("number > $0", a, k);
    });
    run("default ctor arguments", [&] {
        return t->query("TRUEPREDICATE");
    });
    for (const char* q : {"a == 1 && b == 'x'", "a ==", "SUBQUERY(a, $x, $x.b == 1).@count > 0"}) {
        alloc_begin();
        try {
            query_parser::parse(q);
            g_alloc_log = false;
            std::printf("  parse only %s: ok allocs %zu fnv %016llx\n", q, g_alloc_len,
                        (unsigned long long)gw_alloc_fnv());
        }
        catch (const std::exception& e) {
            g_alloc_log = false;
            std::printf("  parse only %s: %s what \"%s\" allocs %zu fnv %016llx\n", q, typeid(e).name(), e.what(),
                        g_alloc_len, (unsigned long long)gw_alloc_fnv());
        }
    }
    // NoArguments' accessors, through its vtable.
    {
        NoArguments na;
        Arguments* volatile ap = &na;
        auto probe = [&](const char* what, auto&& f) {
            try {
                f();
                std::printf("  noargs %s: returned\n", what);
            }
            catch (const std::exception& e) {
                std::printf("  noargs %s: %s what \"%s\" code %d\n", what, typeid(e).name(), e.what(),
                            int(dynamic_cast<const Exception&>(e).code()));
            }
        };
        probe("bool", [&] { ap->bool_for_argument(0); });
        probe("long", [&] { ap->long_for_argument(1); });
        probe("float", [&] { ap->float_for_argument(0); });
        probe("double", [&] { ap->double_for_argument(0); });
        probe("string", [&] { ap->string_for_argument(0); });
        probe("binary", [&] { ap->binary_for_argument(0); });
        probe("timestamp", [&] { ap->timestamp_for_argument(0); });
        probe("objkey", [&] { ap->object_index_for_argument(0); });
        probe("oid", [&] { ap->objectid_for_argument(0); });
        probe("decimal", [&] { ap->decimal128_for_argument(0); });
        probe("uuid", [&] { ap->uuid_for_argument(0); });
        probe("objlink", [&] { ap->objlink_for_argument(0); });
        probe("geo", [&] { ap->geospatial_for_argument(0); });
        probe("list", [&] { ap->list_for_argument(0); });
        probe("is null", [&] { ap->is_argument_null(0); });
        probe("is list", [&] { ap->is_argument_list(0); });
        probe("type", [&] { ap->type_for_argument(0); });
        probe("mixed", [&] { ap->mixed_for_argument(0); });
        std::printf("  noargs typeid %s\n", typeid(*ap).name());
    }
}

static void query_bison_checks()
{
    using namespace realm;
    using namespace realm::query_parser;
    std::printf("query_bison:\n");
    auto report = [](const char* what, auto&& f) {
        std::printf("    %s:\n", what);
        alloc_begin();
        try {
            f();
            alloc_end(what);
            std::printf("      -> ok\n");
        }
        catch (const std::exception& e) {
            alloc_end(what);
            std::printf("      -> %s [%s]\n", util::demangle(typeid(e).name()).c_str(), e.what());
        }
    };
    // Parse one query with a driver of our own: the tree and the node store.
    auto tree = [](const std::string& q) {
        ParserDriver drv;
        try {
            drv.parse(q);
        }
        catch (const std::exception& e) {
            std::printf("      %s [%s] store %zu\n", util::demangle(typeid(e).name()).c_str(), e.what(),
                        BR(drv.m_parse_nodes, DStore).size());
            return;
        }
        std::string o;
        bison_dump(o, drv.result);
        o += " | ";
        bison_dump(o, drv.ordering);
        std::string kinds;
        for (auto& n : BR(drv.m_parse_nodes, DStore))
            kinds += realm::util::demangle(typeid(*n).name()).substr(20, 6) + " ";
        std::printf("      %s\n      store %zu: %s\n", o.c_str(), BR(drv.m_parse_nodes, DStore).size(), kinds.c_str());
    };
    auto many = [&](const char* what, std::vector<std::string> qs) {
        report(what, [&] {
            for (auto& q : qs)
                tree(q);
        });
    };
    many("logic", {"a == 1", "a = 2 && b != 'x'", "a > 1 || b <= 2.5 and not c >= -3", "!(a < 4)", "NOT NOT a =< 1",
                   "TRUEPREDICATE", "falsepredicate", "a <> 1 OR b => 2 AND (c == 3 || d == 4)"});
    many("strings", {"a ==[c] 'x'", "s beginswith 'a'", "s ENDSWITH[c] \"b\"", "s contains 'c'", "s LIKE[c] 'd*'",
                     "s TEXT 'e f'", "s fulltext 'g'", "s BETWEEN {1, 2}", "s != [c] 'q'", "s IN {'a', 'b'}"});
    many("arithmetic", {"a + b * 2 - c / 3 > (d - 1)", "(a) == (b)", "(a + 1) * (b - 2) / 3 == 4", "((1)) == a"});
    many("lists", {"a in {1,2,3}", "ANY a == 1", "ALL list.x > 2", "NONE x == 3", "a == ANY {1, 2}",
                   "a IN ALL {}", "a == NONE {null, true}", "SOME a.b == 1", "{} == a", "a == {1, {2}}"});
    many("constants", {"a == inf", "a == -infinity", "a == +inf", "a == nan", "a == B64\"aGVsbG8=\"",
                       "a == 1.5e3", "a == -.5", "a == T12:34", "a == 2021-01-02@03:04:05",
                       "a == 2021-01-02T03:04:05:678", "a == L3:4", "a == O12", "a == true", "a == FALSE",
                       "a == NULL", "a == nil", "a == $0", "a == ANY $1", "a == ALL $2", "a == obj(\"Person\", 12)",
                       "a == obj('T', $0)", "a == obj('', 1)", "a == bin('abc')", "a == binary(B64\"aGk=\")",
                       "a == 0x1F", "a == 12345678901234567890", "a == -12",
                       "a == uuid(3b241101-e2bb-4255-8caf-4136c566a962)", "a == oid(5f0f3ebd2d5e5a0e1c3e7a4b)",
                       "a == 'a string longer than sixteen'", "a == \"esc\\\"aped\""});
    many("paths", {"a.b.c == 1", "a[0] == 1", "a[FIRST] == 1", "a[last] == 1", "a[*] == 1", "a['key'] == 1",
                   "a[\"k\"].b == 2", "a[$0] == 1", "a[''] == 1", "a[0x10] == 1", "a[SIZE] == 3", "a[size] == 2",
                   "a.@size == 1", "a.@count > 1", "a.@type == 'int'", "$K0 == 1", "$K1.x == 2",
                   "a.b[1][2].c[*].d == 1", "a['a key longer than sixteen chars'] == 1"});
    many("backlinks", {"@links.T.col.x == 1", "@links.T.col.@count > 0", "a.@links.T.c.d == 1",
                       "@links.T.col == 1", "@links.@count > 0", "a.@links.@count == 0",
                       "@links.Table_name_long_enough.column_name_long_enough == 1", "@links[0] == 1",
                       "@links.T[0] == 1", "a.@links.T.c[*] == 1", "x.@links.Table.column.@links.U.v.w == 2"});
    many("keywords as ids", {"beginswith == 1", "endswith.contains.like == 1", "between == 1", "sort.limit == 2",
                             "distinct.ascending.descending == 1", "in == 1", "fulltext == 2", "binary == 3",
                             "first.last.size == 4", "FIRST == 1", "a.SIZE == 1", "@links.sort.limit == 1"});
    many("aggregates", {"list.@max > 1", "items.@sum.price > 2", "items.@avg.x == 1", "items.@min.y < 0",
                        "items.@average.z != 1", "a.b.@max.c == 1", "ANY items.@sum.p > 1"});
    many("subquery", {"SUBQUERY(items, $x, $x.price > 5 && $x.name == 'a').@count > 1",
                      "subquery(a.b, $y, NOT $y.c == 1).@size == 0", "SUBQUERY(items, $x, TRUEPREDICATE).@count > 0",
                      "SUBQUERY(items, $x, $x.price > 5).@sum > 1"});
    many("geo", {"loc GEOWITHIN geoBox([1,2],[3,4])", "loc geowithin geoCircle([1.5, -2], 0.5)",
                 "loc geowithin geoPolygon({[0,0],[1,0],[1,1],[0,0]}, {[0.1,0.1],[0.2,0.1],[0.2,0.2],[0.1,0.1]})",
                 "loc geowithin $0", "loc geowithin geobox([1,2,3.5],[3,4])", "loc geowithin geocircle([1,2],$0)",
                 "loc geowithin geocircle([$0,$1],1)", "loc geowithin geocircle([0x10, 7],1)", "loc geowithin geoCircle([1.5, 2], 0.5)",
                 "loc geowithin geoCircle([10, 7.25], 3)",
                 "loc geowithin geoPolygon({[0,0],[1,0],[0,0]})", "ANY loc geowithin geobox([1,2],[3,4])"});
    many("post query", {"TRUEPREDICATE SORT(a ASC, b.c DESC) DISTINCT(a, b) LIMIT(5) SORT(x ascending)",
                        "a == 1 LIMIT(0x10)", "a == 1 SORT(a DESCENDING) SORT(b ASCENDING)",
                        "TRUEPREDICATE DISTINCT(a.b.c, d[0], e['k'])",
                        "TRUEPREDICATE SORT(a ASC, b ASC, c DESC, d ASC, e DESC, f ASC, g DESC, h ASC, i DESC, j ASC)",
                        "TRUEPREDICATE LIMIT(99999999999999999999)", "TRUEPREDICATE SORT(@links.T.c.d ASC)"});
    many("errors", {"", " ", "a ==", "a == 1 &&", "(a == 1", "a == #", "== 1", "a = 1 b = 2", "SORT(a)",
                    "a[1.5] == 1", "a == 1 LIMIT(x)", "a.b. == 1", "a == 1 SORT(a)", "a == obj(1, 2)",
                    "a == {1, b}", "a geowithin geobox([1],[2])", "SUBQUERY(a, x, b == 1).@count > 0",
                    "a == 1 ) && b == 2", "a == )", "a.@max == 1 2", "@links.x.y.z[1] == 1",
                    "a == 'unterminated", "a == 1 /* c */", "a ===  1", "{1} BETWEEN {1, 2}",
                    "TRUEPREDICATE SORT(a ASC b DESC)"});
    report("deep", [&] {
        std::string q = std::string(300, '(') + "a == 1" + std::string(300, ')');
        tree(q);
        std::string n;
        for (int i = 0; i < 250; ++i)
            n += "!";
        tree(n + "a == 1");
        std::string chain = "a == 0";
        for (int i = 1; i < 120; ++i)
            chain += (i % 3 ? " || a == " : " && a == ") + std::to_string(i);
        tree(chain);
        std::string list = "a IN {";
        for (int i = 0; i < 150; ++i)
            list += (i ? ", " : "") + std::to_string(i);
        tree(list + "}");
        std::string path = "a";
        for (int i = 0; i < 70; ++i)
            path += i % 2 ? ".b" : "[3]";
        tree(path + " == 1");
        std::string arith = "1";
        for (int i = 0; i < 230; ++i)
            arith = "(" + arith + " + a)";
        tree(arith + " == 2");
    });
    report("debug trace", [&] {
        for (const char* q : {"a == 1 SORT(b DESC)", "loc geowithin geobox([1,2,3],[3,4.5])",
                              "loc geowithin geocircle([1,2],0.5)", "a == ) && b", "@links.x[0] == 1",
                              "a[2] ==[c] 'x' && ANY b.@sum.c > 1.5 || c.@size BETWEEN {1, 2}", "x == #",
                              "a == 1 2", "a == {} LIMIT(3) DISTINCT(c)", "TRUEPREDICATE", ""}) {
            ParserDriver drv;
            bison_run(drv, q, 1);
        }
        ParserDriver drv;
        bison_run(drv, "a == 1 && (b == 2", 0);
    });
    report("parser api", [&] {
        ParserDriver drv;
        BR(drv, DBuf).assign("a == 1\0\0", 8);
        drv.scan_begin(drv.m_yyscanner, false);
        yy::parser p(drv, drv.m_yyscanner);
        std::printf("      parse %d\n", p.parse());
        yy::parser::symbol_type la;
        std::string names;
        for (int k = 0; k < 114; ++k)
            names += yy::parser::symbol_name(yy::parser::symbol_kind_type(k)) + "|";
        std::printf("      %s\n", names.c_str());
        for (const char* s : {"\"a\\\\b\"", "\"it's\"", "\"x,y\"", "\"\\n\"", "plain", "\"\"", "\"a,b\"", "\"a\\\\\"",
                              "\"a longer quoted name than sixteen\""})
            std::printf("      tnamerr '%s'\n", BF(YTnamerr)(s).c_str());
        // After a parse the stack holds the start state only.
        for (int len : {0, 1, 2, 5}) {
            std::vector<yy::parser::symbol_kind_type> arg(6, yy::parser::symbol_kind_type(-7));
            yy::parser::context ctx(p, la);
            int n = ctx.expected_tokens(len == 0 ? nullptr : arg.data(), len == 1 ? 0 : len);
            std::printf("      expected %d: %d [%d %d %d %d %d %d] token %d\n", len, n, arg[0], arg[1], arg[2], arg[3],
                        arg[4], arg[5], int(ctx.token()));
        }
        for (auto tok : {yy::parser::symbol_type(yy::parser::token::TOK_ID, std::string("ident")),
                         yy::parser::symbol_type(yy::parser::token::TOK_END), yy::parser::symbol_type()}) {
            yy::parser::context ctx2(p, tok);
            yy::parser::symbol_kind_type arg[5] = {};
            int nargs = (p.*BF(YArgs))(ctx2, arg, 5);
            std::string msg = (p.*BF(YMsg))(ctx2);
            std::printf("      args %d [%d %d] msg '%s'\n", nargs, arg[0], arg[1], msg.c_str());
            std::printf("      args null %d\n", (p.*BF(YArgs))(ctx2, nullptr, 5));
        }
        std::printf("     ");
        for (int s : {0, 3, 70, 120, 200})
            for (int k : {78, 80, 90, 113})
                std::printf(" %d", int(BF(YGoto)((unsigned char)s, k)));
        std::printf("\n      %d %d %d %d\n", BF(YPact)(-160), BF(YPact)(-1), BF(YTable)(-1), BF(YTable)(0));
        p.error(yy::parser::syntax_error("a syntax error message, longer"));
        std::printf("      '%s' %d\n", BR(drv, DErr).c_str(), int(BR(drv, DPErr)));
        try {
            throw yy::parser::syntax_error("thrown");
        }
        catch (const std::runtime_error& e) {
            std::printf("      caught %s %s\n", realm::util::demangle(typeid(e).name()).c_str(), e.what());
        }
        auto heap = std::make_unique<yy::parser>(drv, drv.m_yyscanner);
        heap.reset();
        (p.*BF(YPop))(0);
    });
    report("queries", [&] {
        Group g;
        TableRef t = g.add_table("class_T");
        ColKey ci = t->add_column(type_Int, "i");
        t->add_column(type_String, "s");
        t->add_column_list(type_Int, "li");
        for (int i = 0; i < 4; ++i)
            t->create_object().set(ci, i);
        std::vector<Mixed> args{Mixed(2), Mixed(3)};
        for (const char* q : {"i > $0 && s == nil", "li.@max > 1 || i IN {1, 3}", "ANY li == $1",
                              "TRUEPREDICATE SORT(i DESC) LIMIT($0)", "i == 1 SORT(s ASC) DISTINCT(i) LIMIT(2)",
                              "i + 1 == 2", "@links.class_T.x == 1", "nosuch == 1"}) {
            try {
                std::printf("      %zu\n", t->query(q, args).count());
            }
            catch (const std::exception& e) {
                std::printf("      %s\n", e.what());
            }
        }
    });
}

int main()
{
    if (std::getenv("RQY_CHILD")) {
        g_alloc_log = false;
        qy_child();
        std::fflush(stdout);
        return failures ? 1 : 0;
    }
    if (std::getenv("RDICT_CHILD")) {
        g_alloc_log = false;
        dict_child();
        std::fflush(stdout);
        return failures ? 1 : 0;
    }
    if (std::getenv("RLST_CHILD")) {
        g_alloc_log = false;
        lst_child();
        std::fflush(stdout);
        return failures ? 1 : 0;
    }
    if (std::getenv("RTBL_CHILD")) {
        g_alloc_log = false;
        tbl_child();
        std::fflush(stdout);
        return failures ? 1 : 0;
    }
    if (std::getenv("RCP_CHILD")) {
        g_alloc_log = false;
        cp_child();
        std::fflush(stdout);
        return failures ? 1 : 0;
    }
    if (std::getenv("ROBJ_CHILD")) {
        g_alloc_log = false;
        obj_child();
        std::fflush(stdout);
        return failures ? 1 : 0;
    }
    if (std::getenv("RQX_CHILD")) {
        g_alloc_log = false;
        qx_child();
        std::fflush(stdout);
        return failures ? 1 : 0;
    }
    if (std::getenv("RQE_CHILD")) {
        g_alloc_log = false;
        qe_child();
        std::fflush(stdout);
        return failures ? 1 : 0;
    }
    if (std::getenv("RCL_CHILD")) {
        g_alloc_log = false;
        cluster_child();
        std::fflush(stdout);
        return failures ? 1 : 0;
    }
    if (std::getenv("RCT_CHILD")) {
        g_alloc_log = false;
        cluster_tree_child();
        std::fflush(stdout);
        return failures ? 1 : 0;
    }
    if (std::getenv("RGROUP_CHILD")) {
        g_alloc_log = false;
        group_child();
        return failures ? 1 : 0;
    }
    if (std::getenv("RGW_CHILD")) {
        group_writer_child();
        return failures ? 1 : 0;
    }
    using namespace realm;
    g_alloc_log = false;
    g_startup_allocs = startup_allocs_sorted();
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
    mixed_checks();
    history_checks();
    backup_checks();
    time_checks();
    demangle_checks();
    basic_system_errors_checks();
    memory_stream_checks();
    fifo_checks();
    status_checks();
    terminate_checks();
    backtrace_checks();
    sha_crypto_checks();
    column_binary_checks();
    global_key_checks();
    tokenizer_checks();
    global_key_extract_checks();
    exceptions_checks();
    error_codes_checks();
    replication_checks();
    serializer_checks();
    copy_replication_checks();
    logger_checks();
    table_view_checks();
    set_checks();
    sort_descriptor_checks();
    collection_checks();
    version_checks();
    misc_ext_errors_checks();
    misc_errors_checks();
    random_checks();
    resource_limits_checks();
    cli_args_checks();
    platform_info_checks();
    enum_checks();
    json_parser_checks();
    bson_regex_checks();
    simulated_failure_checks();
    timestamp_formatter_checks();
    uri_checks();
    load_file_checks();
    timestamp_logger_checks();
    chunked_binary_checks();
    compression_checks();
    file_checks();
    encrypted_file_mapping_checks();
    group_writer_checks();
    alloc_slab_checks();
    group_checks();
    cluster_tree_checks();
    db_checks();
    transaction_checks();
    index_checks();
    link_translator_checks();
    object_converter_checks();
    geospatial_checks();
    cluster_checks();
    dictionary_checks();
    query_engine_checks();
    to_json_checks();
    query_expression_checks();
    obj_checks();
    collection_parent_checks();
    table_checks();
    list_checks();
    query_checks();
    bson_checks();
    notification_token_checks();
    object_changeset_checks();
    scheduler_checks();
    class_checks();
    weak_realm_notifier_checks();
    index_set_checks();
    object_notifier_checks();
    list_notifier_checks();
    os_collection_checks();
    os_list_checks();
    os_dictionary_checks();
    results_notifier_checks();
    collection_notifier_checks();
    sectioned_results_checks();
    deep_change_checker_checks();
    object_store_checks();
    os_set_checks();
    external_commit_helper_checks();
    collection_change_builder_checks();
    object_store_uuid_checks();
    object_checks();
    schema_checks();
    object_schema_checks();
    transact_log_handler_checks();
    shared_realm_checks();
    realm_coordinator_checks();
    results_checks();
    keypath_mapping_checks();
    query_flex_checks();
    query_bison_checks();
    driver_checks();
    c_api_util_checks();
    c_api_scheduler_checks();
    c_api_logging_checks();
    c_api_set_checks();
    c_api_error_checks();

    if (failures) {
        std::printf("unwind-check: %d failure(s)\n", failures);
        return 1;
    }
    return 0;
}
