// Many processes with many threads that use one file at the same time, through the public C API.
//
//   crowd_probe init <new.realm> <shared> [encrypted]                        makes the file, and memory that all processes share
//   crowd_probe work <file.realm> <shared> <process> <seed> <kill> [encrypted] works until the driver says stop
//   crowd_probe verify <file.realm> <shared> [encrypted]                     checks and prints the content when all is over
//
// `crash_check.py` starts the processes, of both stacks at once, and ends some of them with SIGKILL, also in the middle of a
// commit: with `kill`, a process ends itself at one of its next calls of `msync` or `fsync`.
//
// What must be true at any time, in every version of the file:
//   - Money only moves between accounts, so the sum of the balances never changes.
//   - Each commit adds one to the number of its writer and one to the total, so these are always the same.
//   - The log of a writer has its last numbers, without a gap.
// And what a writer was told to be committed is there after its process has ended, and at most one commit more.
#include "../c_api/probe.hpp"

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <map>
#include <thread>

#include <csignal>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

namespace {

constexpr size_t PROCESSES = 16, WRITERS = 3, ACCOUNTS = 40, LOG = 20;
constexpr int64_t MONEY = 1000;
/// The exit code if another process ended in the middle of a commit. All must close the file then, as in C++.
constexpr int SESSION_IS_OVER = 77;

using Clock = std::chrono::steady_clock;
using std::chrono::milliseconds;
using std::chrono::seconds;

/// What the processes share. It stays when one is killed.
struct Shared {
    /// 0: work. 1: write nothing more. 2: the callbacks must have come to an end. 3: stop.
    std::atomic<uint32_t> phase;
    std::atomic<uint32_t> writers_done[PROCESSES];
    /// The commits that each writer knows to have happened.
    std::atomic<int64_t> committed[PROCESSES][WRITERS];
    /// What was done, for the report.
    std::atomic<uint64_t> commits, async_commits, reads, handed_over, notifications, compactions, listeners;
};

uint8_t encryption_key[64];
bool encrypted = false;
Shared* shared = nullptr;
std::string path;
size_t process = 0;

/// The number of syncs until this process ends itself, or 0.
std::atomic<int64_t> syncs_left{0};

void count_sync()
{
    if (syncs_left.load(std::memory_order_relaxed) > 0 && syncs_left.fetch_sub(1) == 1)
        kill(getpid(), SIGKILL);
}

[[noreturn]] void wrong(const std::string& what)
{
    std::fprintf(stderr, "process %zu: %s\n", process, what.c_str());
    std::fflush(stderr);
    std::abort();
}

/// Fails with the last error, or ends the process if that is about the end of another one.
void must(bool ok, const char* what)
{
    if (ok)
        return;
    realm_error_t err;
    std::string text = realm_get_last_error(&err) ? err.message : "no error";
    if (text.find("Crash of other process detected") != std::string::npos)
        _exit(SESSION_IS_OVER);
    wrong(std::string(what) + ": " + text);
}

} // namespace

extern "C" {
int msync(void* addr, size_t size, int flags)
{
    count_sync();
    // To wait for the disk is of no use here.
    (void)flags;
    return int(syscall(SYS_msync, addr, size, MS_ASYNC));
}
int fsync(int)
{
    count_sync();
    return 0;
}
}

namespace {

/// The event loop of a thread.
struct Loop {
    std::mutex mutex;
    std::condition_variable changed;
    std::deque<realm_work_queue_t*> work;
    std::thread::id thread = std::this_thread::get_id();
    /// It has the queue of the work, so it must be there for as long as there can be work.
    Ptr<realm_scheduler_t> scheduler = own(realm_scheduler_new(
        this, nullptr, [](realm_userdata_t p, realm_work_queue_t* work) { static_cast<Loop*>(p)->push(work); },
        [](realm_userdata_t p) { return static_cast<Loop*>(p)->thread == std::this_thread::get_id(); },
        [](const realm_userdata_t a, const realm_userdata_t b) { return a == b; }, [](realm_userdata_t) { return true; }));

    void push(realm_work_queue_t* next)
    {
        std::lock_guard lock(mutex);
        work.push_back(next);
        changed.notify_all();
    }

    /// Does all work, and waits for some if there is none.
    void perform(milliseconds wait)
    {
        std::unique_lock lock(mutex);
        if (work.empty() && wait.count())
            changed.wait_for(lock, wait, [&] { return !work.empty(); });
        while (!work.empty()) {
            auto next = work.front();
            work.pop_front();
            lock.unlock();
            realm_scheduler_perform_work(next);
            lock.lock();
        }
    }
};

realm_value_t integer(int64_t i)
{
    realm_value_t v{};
    v.type = RLM_TYPE_INT;
    v.integer = i;
    return v;
}

/// A frozen realm for another thread, with its total.
struct Snapshot {
    Ptr<realm_t> realm;
    int64_t total;
};
struct Handover {
    std::mutex mutex;
    std::deque<Snapshot> snapshots;
    std::deque<std::pair<Ptr<realm_thread_safe_reference_t>, int64_t>> references;
} handover;

struct View {
    Loop& loop;
    Ptr<realm_t> realm;
    std::map<std::string, realm_class_key_t> classes;
    std::map<std::string, realm_property_key_t> keys;

    explicit View(Loop& loop)
        : loop(loop)
    {
    }

    void open()
    {
        auto config = own(realm_config_new());
        realm_config_set_path(config.get(), path.c_str());
        realm_config_set_cached(config.get(), false);
        // The first realm of a process decides whether that hears of the commits of the others.
        realm_config_set_automatic_change_notifications(config.get(), true);
        realm_config_set_scheduler(config.get(), loop.scheduler.get());
        if (encrypted)
            must(realm_config_set_encryption_key(config.get(), encryption_key, 64), "key");
        const realm_property_info_t account[] = {
            {"_id", "", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, "", "", 0, RLM_PROPERTY_PRIMARY_KEY},
            {"balance", "", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, "", "", 0, RLM_PROPERTY_INDEXED},
        };
        const realm_property_info_t writer[] = {
            {"_id", "", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, "", "", 0, RLM_PROPERTY_PRIMARY_KEY},
            {"commits", "", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, "", "", 0, 0},
            {"log", "", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_LIST, "", "", 0, 0},
            {"text", "", RLM_PROPERTY_TYPE_STRING, RLM_COLLECTION_TYPE_NONE, "", "", 0, 0},
        };
        const realm_class_info_t infos[] = {{"Account", "_id", 2, 0, 0, 0}, {"Writer", "_id", 4, 0, 0, 0}};
        const realm_property_info_t* lists[] = {account, writer};
        auto schema = own(realm_schema_new(infos, 2, lists));
        realm_config_set_schema(config.get(), schema.get());
        realm_config_set_schema_version(config.get(), 1);
        realm = own(realm_open(config.get()));
        must(bool(realm), "realm_open");
        find_keys();
    }

    void find_keys()
    {
        for (const char* name : {"Account", "Writer"}) {
            bool found = false;
            realm_class_info_t info;
            must(realm_find_class(realm.get(), name, &found, &info) && found, "realm_find_class");
            classes[name] = info.key;
            for (const char* property : {"balance", "commits", "log", "text"}) {
                realm_property_info_t p;
                must(realm_find_property(realm.get(), info.key, property, &found, &p), "realm_find_property");
                if (found)
                    keys[property] = p.key;
            }
        }
    }

    Ptr<realm_object_t> find(realm_t* realm, const char* cls, int64_t id)
    {
        auto obj = own(realm_object_find_with_primary_key(realm, classes[cls], integer(id), nullptr));
        must(bool(obj), "an object is missing");
        return obj;
    }

    int64_t get(realm_object_t* obj, const char* property)
    {
        realm_value_t v;
        must(realm_get_value(obj, keys[property], &v), "realm_get_value");
        return v.integer;
    }

    void set(realm_object_t* obj, const char* property, realm_value_t v)
    {
        must(realm_set_value(obj, keys[property], v, false), "realm_set_value");
    }

    /// The object with this number has the total.
    static constexpr int64_t TOTAL = -1;

    /// Checks all that must be true, and returns the total.
    int64_t check_all(realm_t* realm)
    {
        auto accounts = own(realm_object_find_all(realm, classes["Account"]));
        must(bool(accounts), "accounts");
        size_t count = 0;
        must(realm_results_count(accounts.get(), &count), "count");
        int64_t sum = 0, rich = 0;
        for (size_t i = 0; i < count; ++i) {
            auto obj = own(realm_results_get_object(accounts.get(), i));
            must(bool(obj), "account");
            const int64_t balance = get(obj.get(), "balance");
            sum += balance;
            rich += balance == MONEY;
        }
        realm_value_t aggregate;
        bool found = false;
        must(realm_results_sum(accounts.get(), keys["balance"], &aggregate, &found), "sum");
        if (count != ACCOUNTS || sum != int64_t(ACCOUNTS) * MONEY || aggregate.integer != sum)
            wrong("there are " + std::to_string(count) + " accounts with " + std::to_string(sum));
        // This uses the search index.
        realm_value_t arg = integer(MONEY);
        realm_query_arg_t args{1, false, &arg};
        auto query = own(realm_query_parse(realm, classes["Account"], "balance == $0", 1, &args));
        must(bool(query) && realm_query_count(query.get(), &count), "query");
        if (int64_t(count) != rich)
            wrong("the index finds " + std::to_string(count) + " accounts and not " + std::to_string(rich));

        int64_t total = 0;
        for (size_t id = 0; id < PROCESSES * WRITERS; ++id) {
            auto writer = find(realm, "Writer", int64_t(id));
            const int64_t commits = get(writer.get(), "commits");
            total += commits;
            auto log = own(realm_get_list(writer.get(), keys["log"]));
            must(bool(log) && realm_list_size(log.get(), &count), "log");
            if (int64_t(count) != std::min<int64_t>(commits, LOG))
                wrong("a log has the wrong size");
            for (size_t i = 0; i < count; ++i) {
                realm_value_t v;
                must(realm_list_get(log.get(), i, &v), "realm_list_get");
                if (v.integer != commits - int64_t(count) + int64_t(i) + 1)
                    wrong("a log has a gap");
            }
        }
        const int64_t expected = get(find(realm, "Writer", TOTAL).get(), "commits");
        if (total != expected)
            wrong("the writers have " + std::to_string(total) + " commits, but the total is " + std::to_string(expected));
        ++shared->reads;
        return total;
    }
};

struct Writer {
    Loop loop;
    View view{loop};
    Random random;
    size_t number;
    std::atomic<int64_t>& committed;
    int64_t id;
    std::string text;

    Writer(uint64_t seed, size_t number)
        : random{seed * 1000003 + number}
        , number(number)
        , committed(shared->committed[process][number])
        , id(int64_t(process * WRITERS + number))
    {
    }

    void append(realm_object_t* writer, int64_t commits)
    {
        auto log = own(realm_get_list(writer, view.keys["log"]));
        size_t size = 0;
        must(bool(log) && realm_list_size(log.get(), &size), "log");
        must(realm_list_insert(log.get(), size, integer(commits)), "realm_list_insert");
        if (size == LOG)
            must(realm_list_erase(log.get(), 0), "realm_list_erase");
    }

    void write()
    {
        auto realm = view.realm.get();
        must(realm_begin_write(realm), "realm_begin_write");
        auto writer = view.find(realm, "Writer", id);
        const int64_t before = view.get(writer.get(), "commits");
        if (before != committed)
            wrong("writer " + std::to_string(id) + " has " + std::to_string(before) + " commits and not " +
                  std::to_string(committed));
        for (size_t i = 0, n = 1 + random.below(4); i < n; ++i) {
            auto from = view.find(realm, "Account", int64_t(random.below(ACCOUNTS)));
            auto to = view.find(realm, "Account", int64_t(random.below(ACCOUNTS)));
            const int64_t amount = int64_t(random.below(200));
            view.set(from.get(), "balance", integer(view.get(from.get(), "balance") - amount));
            view.set(to.get(), "balance", integer(view.get(to.get(), "balance") + amount));
        }
        auto total = view.find(realm, "Writer", View::TOTAL);
        view.set(total.get(), "commits", integer(view.get(total.get(), "commits") + 1));
        view.set(writer.get(), "commits", integer(before + 1));
        append(writer.get(), before + 1);
        text.assign(random.one_in(20) ? random.below(100000) : random.below(300), char('a' + random.below(26)));
        realm_value_t v{};
        v.type = RLM_TYPE_STRING;
        v.string = {text.data(), text.size()};
        view.set(writer.get(), "text", v);
        if (random.one_in(12)) {
            must(realm_rollback(realm), "realm_rollback");
            return;
        }
        if (random.one_in(4)) {
            commit_async();
            ++shared->async_commits;
        }
        else {
            must(realm_commit(realm), "realm_commit");
        }
        committed = before + 1;
        ++shared->commits;
    }

    void commit_async()
    {
        bool done = false;
        must(realm_async_commit(
                 view.realm.get(),
                 [](realm_userdata_t p, bool error, const char* text) {
                     if (error)
                         wrong(std::string("asynchronous commit: ") + text);
                     *static_cast<bool*>(p) = true;
                 },
                 &done, nullptr, random.one_in(2), nullptr),
             "realm_async_commit");
        // If another process ends in a commit, this one waits forever. Its other threads end it then, or the driver does.
        while (!done)
            loop.perform(milliseconds(20));
    }

    void give()
    {
        auto total = view.check_all(view.realm.get());
        if (random.one_in(2)) {
            auto frozen = own(realm_freeze(view.realm.get()));
            must(bool(frozen), "realm_freeze");
            // It takes its version of the file at the first use, so that must be before this realm moves on.
            must(realm_begin_read(frozen.get()), "realm_begin_read");
            std::lock_guard lock(handover.mutex);
            if (handover.snapshots.size() < 6)
                handover.snapshots.push_back({std::move(frozen), total});
        }
        else {
            auto obj = view.find(view.realm.get(), "Writer", View::TOTAL);
            auto reference = own(realm_create_thread_safe_reference(obj.get()));
            must(bool(reference), "realm_create_thread_safe_reference");
            std::lock_guard lock(handover.mutex);
            if (handover.references.size() < 6)
                handover.references.emplace_back(std::move(reference), total);
        }
    }

    void take()
    {
        Snapshot snapshot{};
        std::pair<Ptr<realm_thread_safe_reference_t>, int64_t> reference;
        {
            std::lock_guard lock(handover.mutex);
            if (!handover.snapshots.empty() && random.one_in(2)) {
                snapshot = std::move(handover.snapshots.front());
                handover.snapshots.pop_front();
            }
            else if (!handover.references.empty()) {
                reference = std::move(handover.references.front());
                handover.references.pop_front();
            }
        }
        if (snapshot.realm) {
            if (view.check_all(snapshot.realm.get()) != snapshot.total)
                wrong("a frozen realm has changed");
            ++shared->handed_over;
        }
        if (reference.first) {
            auto obj = own(realm_object_from_thread_safe_reference(view.realm.get(), reference.first.get()));
            must(bool(obj), "realm_object_from_thread_safe_reference");
            must(realm_refresh(view.realm.get(), nullptr), "realm_refresh");
            if (view.get(obj.get(), "commits") < reference.second)
                wrong("an object from another thread is older than it was there");
            ++shared->handed_over;
        }
    }

    void run()
    {
        view.open();
        // One commit may have happened before the process could tell.
        must(realm_refresh(view.realm.get(), nullptr), "realm_refresh");
        const int64_t now = view.get(view.find(view.realm.get(), "Writer", id).get(), "commits");
        if (now != committed && now != committed + 1)
            wrong("writer " + std::to_string(id) + " had " + std::to_string(committed) + " commits, and now there are " +
                  std::to_string(now));
        committed = now;
        while (shared->phase == 0) {
            loop.perform(milliseconds(0));
            switch (random.below(12)) {
                case 0:
                case 1:
                case 2:
                    must(realm_refresh(view.realm.get(), nullptr), "realm_refresh");
                    view.check_all(view.realm.get());
                    break;
                case 3:
                    give();
                    break;
                case 4:
                    take();
                    break;
                case 5:
                    if (random.one_in(4)) {
                        must(realm_close(view.realm.get()), "realm_close");
                        view.open();
                    }
                    break;
                case 6:
                    // It works only if nothing else has the file open.
                    if (random.one_in(4)) {
                        bool did_compact = false;
                        must(realm_compact(view.realm.get(), &did_compact), "realm_compact");
                        shared->compactions += did_compact;
                    }
                    break;
                case 7:
                    // Stays at an old version for some time.
                    std::this_thread::sleep_for(milliseconds(random.below(20)));
                    view.check_all(view.realm.get());
                    break;
                default:
                    write();
            }
        }
        must(realm_close(view.realm.get()), "realm_close");
    }
};

/// Never asks for changes. It gets them only because other threads and processes tell this one.
struct Listener {
    Loop loop;
    View view{loop};
    int64_t last = 0;

    void changed()
    {
        ++shared->notifications;
        const int64_t total = view.check_all(view.realm.get());
        if (total < last)
            wrong("a listener goes back to an older version");
        last = total;
    }

    void run()
    {
        view.open();
        auto accounts = own(realm_object_find_all(view.realm.get(), view.classes["Account"]));
        auto token = own(realm_results_add_notification_callback(
            accounts.get(), this, nullptr, nullptr,
            [](realm_userdata_t p, const realm_collection_changes_t*) { static_cast<Listener*>(p)->changed(); }));
        must(bool(token), "realm_results_add_notification_callback");
        auto realm_token = own(realm_add_realm_changed_callback(
            view.realm.get(), [](realm_userdata_t p) { static_cast<Listener*>(p)->changed(); }, this, nullptr));
        must(bool(realm_token), "realm_add_realm_changed_callback");
        while (shared->phase < 2)
            loop.perform(milliseconds(20));
        int64_t committed = 0;
        for (auto& all : shared->committed)
            for (auto& one : all)
                committed += one;
        const auto end = Clock::now() + seconds(30);
        // A killed writer can have one commit that it did not tell, so there can be more.
        while (last < committed) {
            if (Clock::now() > end)
                wrong("a listener still sees " + std::to_string(last) + " of " + std::to_string(committed) + " commits");
            loop.perform(milliseconds(20));
        }
        ++shared->listeners;
        realm_token.reset();
        token.reset();
        accounts.reset();
        must(realm_close(view.realm.get()), "realm_close");
    }
};

void map_shared(const char* name)
{
    int fd = open(name, O_RDWR | O_CREAT | O_CLOEXEC, 0644);
    check(fd >= 0 && ftruncate(fd, sizeof(Shared)) == 0, "the shared memory");
    void* addr = mmap(nullptr, sizeof(Shared), PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    check(addr != MAP_FAILED, "mmap");
    shared = static_cast<Shared*>(addr);
    close(fd);
}

int init()
{
    Loop loop;
    View view(loop);
    view.open();
    auto realm = view.realm.get();
    must(realm_begin_write(realm), "begin");
    for (size_t i = 0; i < ACCOUNTS; ++i) {
        auto obj = own(realm_object_create_with_primary_key(realm, view.classes["Account"], integer(int64_t(i))));
        view.set(obj.get(), "balance", integer(MONEY));
    }
    for (int64_t i = -1; i < int64_t(PROCESSES * WRITERS); ++i)
        must(bool(own(realm_object_create_with_primary_key(realm, view.classes["Writer"], integer(i)))), "create");
    must(realm_commit(realm), "commit");
    view.check_all(realm);
    must(realm_close(realm), "close");
    return 0;
}

int work(uint64_t seed, int64_t kill)
{
    syncs_left = kill;
    std::vector<std::thread> threads;
    for (size_t i = 0; i < WRITERS; ++i)
        threads.emplace_back([=] { std::make_unique<Writer>(seed, i)->run(); });
    std::thread listener([] { std::make_unique<Listener>()->run(); });
    for (auto& thread : threads)
        thread.join();
    {
        std::lock_guard lock(handover.mutex);
        handover.snapshots.clear();
        handover.references.clear();
    }
    shared->writers_done[process] = 1;
    listener.join();
    return 0;
}

int verify()
{
    Loop loop;
    View view(loop);
    view.open();
    must(realm_begin_read(view.realm.get()), "begin");
    view.check_all(view.realm.get());
    for (size_t p = 0; p < PROCESSES; ++p)
        for (size_t i = 0; i < WRITERS; ++i) {
            auto obj = view.find(view.realm.get(), "Writer", int64_t(p * WRITERS + i));
            const int64_t now = view.get(obj.get(), "commits"), told = shared->committed[p][i];
            if (now != told && now != told + 1)
                wrong("a commit is lost");
        }
    dump(view.realm.get());
    std::fprintf(stderr,
                 "%llu commits (%llu asynchronous), %llu versions checked, %llu handed to another thread, %llu notifications, "
                 "%llu compactions, %llu listeners saw the end\n",
                 (unsigned long long)shared->commits, (unsigned long long)shared->async_commits,
                 (unsigned long long)shared->reads, (unsigned long long)shared->handed_over,
                 (unsigned long long)shared->notifications, (unsigned long long)shared->compactions,
                 (unsigned long long)shared->listeners);
    return 0;
}

} // namespace

int main(int argc, char** argv)
{
    realm_set_log_level(RLM_LOG_LEVEL_OFF);
    for (size_t i = 0; i < sizeof(encryption_key); ++i)
        encryption_key[i] = uint8_t(i * 37 + 1);
    if (argc > 1 && std::strcmp(argv[argc - 1], "encrypted") == 0) {
        encrypted = true;
        --argc;
    }
    if (argc < 4) {
        std::fprintf(stderr, "usage: init|verify <file.realm> <shared> [encrypted]\n"
                             "       work <file.realm> <shared> <process> <seed> <kill> [encrypted]\n");
        return 2;
    }
    path = argv[2];
    map_shared(argv[3]);
    if (std::strcmp(argv[1], "init") == 0)
        return init();
    if (std::strcmp(argv[1], "verify") == 0)
        return verify();
    check(argc == 7, "work needs a process, a seed and a number of syncs");
    process = std::strtoull(argv[4], nullptr, 10);
    return work(std::strtoull(argv[5], nullptr, 10), std::strtoll(argv[6], nullptr, 10));
}
