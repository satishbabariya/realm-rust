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
    m.unlock();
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

    if (failures) {
        std::printf("unwind-check: %d failure(s)\n", failures);
        return 1;
    }
    return 0;
}
