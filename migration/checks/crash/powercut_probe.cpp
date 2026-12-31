// What is in a file after a crash, through the public C API.
//
//   powercut_probe run <seed> <operations> <new.realm> [encrypted]    crashes at each step of random commits
//   powercut_probe fail <seed> <operations> <new.realm> [encrypted]   a call to the system fails during each commit
//   powercut_probe retry <seed> <operations> <new.realm> [encrypted]  the same, and then crashes in the commits after that
//   powercut_probe dump <file.realm> [encrypted]                      prints the whole content of a file
//
// The probe has its own `msync`, `fsync`, `pwrite` and so on, which this program calls in place of those of the system. They
// know what is certainly on the disk: what was there at the last sync. When one is called, the process could end there, or
// the machine could lose power:
//
//   - If only the process ends, the file has all that was written.
//   - If the power fails, each block that was written after the last sync is on the disk or not, in any combination. For an
//     encrypted file, only `encrypted-any` tries this. `encrypted` tries all or nothing, because C++ cannot do more (see `crash`).
//
// Such files are made in memory, and opened after the operation. Each must have exactly the content of before the commit
// that was going on, or of after it, and it must be possible to write to it. When a commit has returned, only the content of
// after it is right.
//
// `retry` is only for the port. After a commit that failed in its last step, C++ writes into the part of the file that the header still
// has as the current version.
//
// It prints the calls in their order, so both stacks must also sync the same parts of the file at the same moments.
#include "../c_api/probe.hpp"

#include <atomic>
#include <cerrno>
#include <chrono>
#include <condition_variable>
#include <map>
#include <set>

#include <fcntl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

namespace {

uint8_t encryption_key[64];
bool encrypted = false;
/// Whether this stack syncs between the numbers of the encrypted pages and the pages.
bool survives_power_cut = false;

// ---- The disk ----

std::string read_file(const std::string& path)
{
    std::string data;
    int fd = open(path.c_str(), O_RDONLY | O_CLOEXEC);
    if (fd < 0)
        return data;
    struct stat st;
    check(fstat(fd, &st) == 0, "fstat");
    data.resize(size_t(st.st_size));
    size_t done = 0;
    while (done < data.size()) {
        ssize_t n = pread(fd, data.data() + done, data.size() - done, off_t(done));
        check(n > 0, "pread");
        done += size_t(n);
    }
    close(fd);
    return data;
}

void write_file(const std::string& path, const std::string& data)
{
    int fd = open(path.c_str(), O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
    check(fd >= 0, "open");
    size_t done = 0;
    while (done < data.size()) {
        ssize_t n = write(fd, data.data() + done, data.size() - done);
        check(n > 0, "write");
        done += size_t(n);
    }
    close(fd);
}

/// A file that can be there after a crash.
struct Image {
    std::string data;
    /// Whether the commit that was going on may be missing.
    bool may_be_old;
    size_t event;
    const char* kind;
};

struct Disk {
    std::mutex mutex;
    std::atomic<bool> active{false};
    std::string path;
    Random random{0};
    /// What is on the disk for certain. The key is the name of the file.
    std::map<std::string, std::string> synced;
    std::vector<Image> images;
    std::set<size_t> hashes;
    /// If a commit is going on. If not, the last one must be there.
    bool in_commit = false;
    size_t events = 0;
    size_t copied = 0;
    /// The number of the event that fails, or 0.
    size_t failing = 0;
    int failing_errno = 0;
    /// Everything after the failure is still possible. This says that the failure happened.
    bool failed = false;
    /// Whether nothing more gets to the disk after the failure, as if the process had been killed. The calls after it do not fail.
    bool ends_at_failure = false;
    /// How many random blocks sets to try for each event.
    size_t subsets = 3;

    /// The name that this follows for a path: that of the realm, or of its compacted copy.
    std::string name_of(const std::string& other) const
    {
        if (other.compare(0, path.size(), path) != 0)
            return "";
        auto rest = other.substr(path.size());
        for (const char* suffix : {".lock", ".note", ".management", ".crash"})
            if (rest.compare(0, std::strlen(suffix), suffix) == 0)
                return "";
        return other;
    }

    std::string name_of(int fd) const
    {
        char link[64], target[4096];
        std::snprintf(link, sizeof(link), "/proc/self/fd/%d", fd);
        ssize_t n = readlink(link, target, sizeof(target));
        return n > 0 ? name_of(std::string(target, size_t(n))) : "";
    }

    /// The file that is mapped at an address, and where in the file that is.
    std::string name_of(void* addr, size_t& offset) const
    {
        FILE* maps = fopen("/proc/self/maps", "re");
        check(maps, "maps");
        char line[5000];
        std::string name;
        while (fgets(line, sizeof(line), maps)) {
            uintptr_t begin, end;
            unsigned long long start;
            int at = 0;
            if (std::sscanf(line, "%lx-%lx %*s %llx %*s %*s %n", &begin, &end, &start, &at) < 3)
                continue;
            if (uintptr_t(addr) < begin || uintptr_t(addr) >= end)
                continue;
            std::string target = line + at;
            if (!target.empty() && target.back() == '\n')
                target.pop_back();
            name = name_of(target);
            offset = size_t(start + (uintptr_t(addr) - begin));
            break;
        }
        fclose(maps);
        return name;
    }

    void add(std::string data, const char* kind)
    {
        size_t hash = std::hash<std::string>()(data) * 2 + in_commit;
        if (hashes.insert(hash).second)
            images.push_back({std::move(data), in_commit, events, kind});
    }

    /// Adds what can be in the realm if it all ends now.
    void crash()
    {
        const std::string now = read_file(path);
        add(now, "the process ends");
        const std::string& old = synced[path];
        // A disk writes sectors of 512 bytes. An encrypted page has one checksum, so it needs a disk that writes all of its 4096
        // bytes or none.
        const size_t block = encrypted ? 4096 : 512;
        const size_t size = std::max(now.size(), old.size());
        std::vector<size_t> changed;
        for (size_t at = 0; at < size; at += block) {
            auto part = [&](const std::string& data) {
                std::string bytes = at < data.size() ? data.substr(at, block) : "";
                bytes.resize(block);
                return bytes;
            };
            if (part(now) != part(old))
                changed.push_back(at);
        }
        add(old, "the power fails, and nothing was written");
        // A page of an encrypted file and the number that it was encrypted with are in two blocks. C++ has no sync between them. If
        // only the first gets to the disk, it cannot read the page anymore.
        if (encrypted && !survives_power_cut)
            return;
        for (size_t i = 0; i < subsets && !changed.empty(); ++i) {
            // Mostly some, sometimes all but one, or only one.
            const size_t mode = random.below(4), one = changed[random.below(changed.size())];
            std::string data = old;
            data.resize(random.one_in(2) && now.size() >= old.size() ? now.size() : size);
            for (size_t at : changed) {
                bool is_written = mode == 0 ? at == one : mode == 1 ? at != one : random.one_in(2);
                if (is_written && at < now.size())
                    data.replace(at, std::min(block, data.size() - at), now.substr(at, std::min(block, data.size() - at)));
            }
            add(std::move(data), "the power fails, and some blocks were written");
        }
    }

    /// Is called before each call to the system. Returns an error that this call must have.
    int before(const std::string& name, const char* what, size_t offset, size_t size)
    {
        ++events;
        if (failed) {
            // The port first takes back the commit that failed. C++ does not, so the calls differ.
        }
        else if (name != path && std::strcmp(what, "pwrite") == 0) {
            // The stacks divide the bytes of a compacted copy into other parts.
            copied += size;
        }
        else {
            if (copied)
                std::printf(" %zu copied", copied);
            copied = 0;
            std::printf(" %s%s", what, name == path ? "" : "*");
            if (size)
                std::printf(" %zu+%zu", offset, size);
        }
        if (events == failing) {
            failed = true;
            std::printf(" FAILS");
            return failing_errno;
        }
        if (!failing)
            crash();
        return 0;
    }

    /// The bytes are on the disk now.
    void sync(const std::string& name, size_t offset, size_t size)
    {
        if (ends_at_failure && events >= failing)
            return;
        auto now = read_file(name);
        auto& old = synced[name];
        old.resize(now.size());
        size_t end = std::min(size > now.size() ? now.size() : offset + size, now.size());
        if (offset < end)
            old.replace(offset, end - offset, now, offset, end - offset);
    }
} disk;

/// Runs a call to the system for a file that the disk knows.
template <class Name, class Real, class After>
int intercept(Name name_of, const char* what, size_t offset, size_t size, Real real, After after)
{
    if (!disk.active)
        return real();
    std::lock_guard lock(disk.mutex);
    const int saved = errno;
    std::string name = name_of(offset);
    if (name.empty()) {
        errno = saved;
        return real();
    }
    if (int error = disk.before(name, what, offset, size)) {
        errno = error;
        return -1;
    }
    errno = saved;
    int result = real();
    const int error = errno;
    if (result == 0)
        after(name, offset);
    errno = error;
    return result;
}

auto nothing = [](const std::string&, size_t) {};

} // namespace

// ---- The calls to the system ----

extern "C" {

int msync(void* addr, size_t size, int flags) noexcept(false)
{
    return intercept([&](size_t& offset) { return disk.name_of(addr, offset); }, "msync", 0, size,
                     [&] { return int(syscall(SYS_msync, addr, size, flags)); },
                     [&](const std::string& name, size_t offset) { disk.sync(name, offset, size); });
}

int fsync(int fd)
{
    return intercept([&](size_t&) { return disk.name_of(fd); }, "fsync", 0, 0, [&] { return int(syscall(SYS_fsync, fd)); },
                     [&](const std::string& name, size_t) { disk.sync(name, 0, SIZE_MAX); });
}

int fdatasync(int fd)
{
    // Only the port calls this: in the first commit after another process or a failure. So it is not printed, and cannot fail.
    const int result = int(syscall(SYS_fdatasync, fd));
    if (disk.active && result == 0) {
        std::lock_guard lock(disk.mutex);
        const auto name = disk.name_of(fd);
        if (!name.empty())
            disk.sync(name, 0, SIZE_MAX);
    }
    return result;
}

int ftruncate(int fd, off_t size) noexcept
{
    return intercept([&](size_t&) { return disk.name_of(fd); }, "ftruncate", 0, size_t(size),
                     [&] { return int(syscall(SYS_ftruncate, fd, size)); }, nothing);
}
int ftruncate64(int fd, off64_t size) noexcept
{
    return ftruncate(fd, size);
}

int posix_fallocate(int fd, off_t offset, off_t size)
{
    // This returns the error.
    const int saved = errno;
    int result = intercept([&](size_t&) { return disk.name_of(fd); }, "fallocate", size_t(offset), size_t(size),
                           [&] { return int(syscall(SYS_fallocate, fd, 0, offset, size)); }, nothing);
    result = result ? errno : 0;
    errno = saved;
    return result;
}
int posix_fallocate64(int fd, off64_t offset, off64_t size)
{
    return posix_fallocate(fd, offset, size);
}

ssize_t pwrite(int fd, const void* data, size_t size, off_t offset)
{
    ssize_t written = -1;
    int result = intercept([&](size_t&) { return disk.name_of(fd); }, "pwrite", size_t(offset), size,
                           [&] {
                               written = syscall(SYS_pwrite64, fd, data, size, offset);
                               return written < 0 ? -1 : 0;
                           },
                           nothing);
    return result ? -1 : written;
}
ssize_t pwrite64(int fd, const void* data, size_t size, off64_t offset)
{
    return pwrite(fd, data, size, offset);
}

int rename(const char* from, const char* to) noexcept
{
    return intercept([&](size_t&) { return disk.name_of(std::string(from)); }, "rename", 0, 0,
                     [&] { return int(syscall(SYS_renameat, AT_FDCWD, from, AT_FDCWD, to)); },
                     [&](const std::string&, size_t) {
                         // The old file is also possible, which was tried before the call.
                         disk.synced[to] = disk.synced[from];
                         disk.synced.erase(from);
                         disk.crash();
                     });
}
}

namespace {

// ---- The realm ----

/// Asynchronous commits call back here.
struct Queue {
    std::mutex mutex;
    std::condition_variable changed;
    std::deque<realm_work_queue_t*> work;

    void perform()
    {
        std::unique_lock lock(mutex);
        check(changed.wait_for(lock, std::chrono::seconds(60), [&] { return !work.empty(); }), "no work came");
        auto next = work.front();
        work.pop_front();
        lock.unlock();
        realm_scheduler_perform_work(next);
    }
} queue;

const std::vector<Property> PROPERTIES = {
    {"_id", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_PRIMARY_KEY, ""},
    {"int", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_NONE, 0, ""},
    {"text", RLM_PROPERTY_TYPE_STRING, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_INDEXED, ""},
    {"binary", RLM_PROPERTY_TYPE_BINARY, RLM_COLLECTION_TYPE_NONE, 0, ""},
    {"mixed", RLM_PROPERTY_TYPE_MIXED, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, ""},
    {"link", RLM_PROPERTY_TYPE_OBJECT, RLM_COLLECTION_TYPE_NONE, RLM_PROPERTY_NULLABLE, "C"},
    {"list", RLM_PROPERTY_TYPE_INT, RLM_COLLECTION_TYPE_LIST, 0, ""},
    {"dictionary", RLM_PROPERTY_TYPE_STRING, RLM_COLLECTION_TYPE_DICTIONARY, 0, ""},
};

Ptr<realm_t> open_realm(const std::string& path)
{
    auto config = make_config(path.c_str(), RLM_SCHEMA_MODE_AUTOMATIC);
    auto scheduler = own(realm_scheduler_new(
        nullptr, nullptr,
        [](realm_userdata_t, realm_work_queue_t* work) {
            std::lock_guard lock(queue.mutex);
            queue.work.push_back(work);
            queue.changed.notify_all();
        },
        [](realm_userdata_t) { return true; }, [](const realm_userdata_t, const realm_userdata_t) { return true; },
        [](realm_userdata_t) { return true; }));
    realm_config_set_scheduler(config.get(), scheduler.get());
    auto schema = make_schema(PROPERTIES);
    realm_config_set_schema(config.get(), schema.get());
    realm_config_set_schema_version(config.get(), 0);
    if (encrypted)
        check(realm_config_set_encryption_key(config.get(), encryption_key, sizeof(encryption_key)), "key");
    return own(realm_open(config.get()));
}

/// All that a realm has, as a text.
std::string content(realm_t* realm)
{
    char* text = nullptr;
    size_t size = 0;
    FILE* before = stdout;
    std::fflush(stdout);
    stdout = open_memstream(&text, &size);
    dump(realm);
    std::fclose(stdout);
    stdout = before;
    std::string result(text, size);
    std::free(text);
    return result;
}

struct Driver {
    Random random;
    std::string path;
    Values values{random};
    Ptr<realm_t> realm;
    /// Old versions of the realm, which keep their part of the file.
    std::vector<Ptr<realm_t>> frozen;
    std::vector<int64_t> ids;
    int64_t next_id = 0;
    realm_class_key_t cls = 0;
    std::map<std::string, realm_property_key_t> keys;
    std::string old_content;
    /// The contents of commits that returned an error. They can be in the file until the next commit is there.
    std::vector<std::string> failed_contents;
    /// Whether the last operation was no commit.
    bool only_opened = false;
    size_t checked = 0, commits = 0, kept = 0;

    Driver(uint64_t seed, const char* path)
        : random{seed}
        , path(path)
    {
    }

    void open()
    {
        realm = open_realm(path);
        check(bool(realm), "realm_open");
        bool found = false;
        realm_class_info_t info;
        check(realm_find_class(realm.get(), "C", &found, &info) && found, "realm_find_class");
        cls = info.key;
        for (auto& p : PROPERTIES) {
            realm_property_info_t property;
            check(realm_find_property(realm.get(), cls, p.name.c_str(), &found, &property) && found, "realm_find_property");
            keys[p.name] = property.key;
        }
        // A commit that returned an error can be in the file all the same.
        ids.clear();
        for (int64_t id = 0; id < next_id; ++id) {
            auto obj = own(realm_object_find_with_primary_key(realm.get(), cls, values.of(id), &found));
            if (found)
                ids.push_back(id);
        }
    }

    Ptr<realm_object_t> any_object()
    {
        bool found = false;
        auto id = ids[random.below(ids.size())];
        auto obj = own(realm_object_find_with_primary_key(realm.get(), cls, values.of(id), &found));
        check(bool(obj), "realm_object_find_with_primary_key");
        return obj;
    }

    void change()
    {
        std::string text;
        size_t what = ids.size() < 3 ? 0 : random.below(9);
        switch (what) {
            case 0:
            case 1: {
                auto obj = own(realm_object_create_with_primary_key(realm.get(), cls, values.of(next_id)));
                check(bool(obj), "create");
                ids.push_back(next_id++);
                check(realm_set_value(obj.get(), keys["int"], values.of(int64_t(random.next())), false), "int");
                break;
            }
            case 2: {
                size_t ndx = random.below(ids.size());
                bool found = false;
                auto obj = own(realm_object_find_with_primary_key(realm.get(), cls, values.of(ids[ndx]), &found));
                check(realm_object_delete(obj.get()), "delete");
                ids.erase(ids.begin() + ndx);
                break;
            }
            case 3: {
                // Sometimes the file has to grow for this.
                text.resize(random.one_in(8) ? random.below(200000) : random.below(3000), char('a' + random.below(26)));
                auto v = values.of(text);
                v.type = RLM_TYPE_BINARY;
                v.binary = {reinterpret_cast<const uint8_t*>(text.data()), text.size()};
                check(realm_set_value(any_object().get(), keys["binary"], v, false), "binary");
                break;
            }
            case 4:
                check(realm_set_value(any_object().get(), keys["text"], values.get(RLM_PROPERTY_TYPE_STRING), false), "text");
                break;
            case 5: {
                auto v = values.null();
                v.type = RLM_TYPE_LINK;
                v.link = {cls, realm_object_get_key(any_object().get())};
                check(realm_set_value(any_object().get(), keys["link"], random.one_in(4) ? values.null() : v, false), "link");
                break;
            }
            case 6: {
                auto list = own(realm_get_list(any_object().get(), keys["list"]));
                size_t size = 0;
                check(bool(list) && realm_list_size(list.get(), &size), "list");
                if (size > 100 || (size && random.one_in(4)))
                    check(realm_list_erase(list.get(), random.below(size)), "erase");
                else
                    for (size_t i = 0; i < 20; ++i)
                        check(realm_list_insert(list.get(), random.below(size + i + 1), values.of(values.integer())), "insert");
                break;
            }
            case 7: {
                auto dict = own(realm_get_dictionary(any_object().get(), keys["dictionary"]));
                text = "key" + std::to_string(random.below(50));
                check(realm_dictionary_insert(dict.get(), values.of(text), values.get(RLM_PROPERTY_TYPE_STRING), nullptr, nullptr),
                      "dictionary");
                break;
            }
            default:
                check(realm_set_value(any_object().get(), keys["int"], values.of(values.integer()), false), "int");
        }
    }

    void commit_async()
    {
        struct Done {
            bool called = false;
        } done;
        check(realm_async_commit(
                  realm.get(),
                  [](realm_userdata_t data, bool error, const char* text) {
                      if (error)
                          std::printf(" async error %s", text);
                      static_cast<Done*>(data)->called = true;
                  },
                  &done, nullptr, false, nullptr),
              "realm_async_commit");
        while (!done.called)
            queue.perform();
        // The thread that wrote the commit gives the lock back after this.
        for (int i = 0; realm_is_writable(realm.get()) && i < 20000; ++i) {
            queue.perform();
            usleep(100);
        }
    }

    /// Opens the files that a crash can leave.
    void check_images()
    {
        // The commit is over, and nothing is written now.
        {
            std::lock_guard lock(disk.mutex);
            disk.in_commit = false;
            disk.crash();
        }
        auto new_content = content(realm.get());
        // After a failure, a new session can have the version of before or that of the failed commit, and the disk the other one.
        const bool is_undecided = only_opened && !failed_contents.empty();
        for (auto& image : disk.images) {
            const auto crash = path + ".crash";
            write_file(crash, image.data);
            unlink((crash + ".lock").c_str());
            auto fail_image = [&](const char* what) {
                write_file(path + ".crash-kept", image.data);
                std::fprintf(stderr, "commit %zu, event %zu, %s: %s\n", commits, image.event, image.kind, what);
                fail("a crash damages the file");
            };
            auto copy = open_realm(crash);
            if (!copy)
                fail_image("it cannot be opened");
            auto actual = content(copy.get());
            if (actual != new_content && !((image.may_be_old || is_undecided) && (actual == old_content || std::count(failed_contents.begin(), failed_contents.end(), actual))))
                fail_image(actual == old_content ? "a commit that returned is missing" : "the content is wrong");
            // Another commit must be possible, and leave the rest.
            check(realm_begin_write(copy.get()), "begin");
            auto obj = own(realm_object_create_with_primary_key(copy.get(), cls, values.of(int64_t(1) << 40)));
            if (!obj || !realm_commit(copy.get()) || !realm_object_delete((realm_begin_write(copy.get()), obj.get())) ||
                !realm_commit(copy.get()))
                fail_image("it cannot be written to");
            if (content(copy.get()) != actual)
                fail_image("the next commit changes something else");
            obj.reset();
            check(realm_close(copy.get()), "close");
            copy.reset();
            ++checked;
            // Some files are for the other stack, and for the check of the structure.
            if (checked % 97 == 1 && kept < 6)
                write_file(path + ".kept" + std::to_string(kept++), image.data);
        }
        disk.images.clear();
        disk.hashes.clear();
        if (is_undecided)
            failed_contents.push_back(std::move(old_content));
        else
            failed_contents.clear();
        old_content = std::move(new_content);
    }

    void operation()
    {
        auto begin = [&] {
            std::lock_guard lock(disk.mutex);
            disk.in_commit = true;
        };
        std::printf("commit %zu:", commits);
        only_opened = false;
        if (random.one_in(15)) {
            // Compaction needs the only realm of the file.
            frozen.clear();
            std::printf(" compact");
            begin();
            bool did_compact = false;
            if (!realm_compact(realm.get(), &did_compact))
                print_error();
            std::printf(" %d", did_compact);
        }
        else if (random.one_in(15)) {
            frozen.clear();
            std::printf(" open again");
            only_opened = true;
            begin();
            check(realm_close(realm.get()), "realm_close");
            realm.reset();
            open();
        }
        else {
            check(realm_begin_write(realm.get()), "realm_begin_write");
            for (size_t i = 0, n = 1 + random.below(random.one_in(10) ? 40 : 6); i < n; ++i)
                change();
            begin();
            if (random.one_in(4)) {
                std::printf(" async");
                commit_async();
            }
            else {
                check(realm_commit(realm.get()), "realm_commit");
            }
            if (random.one_in(5))
                frozen.push_back(own(realm_freeze(realm.get())));
            if (frozen.size() > 3 || (!frozen.empty() && random.one_in(8)))
                frozen.erase(frozen.begin() + random.below(frozen.size()));
        }
        ++commits;
    }

    void start()
    {
        open();
        old_content = content(realm.get());
        std::lock_guard lock(disk.mutex);
        disk.path = path;
        disk.synced[path] = read_file(path);
        disk.active = true;
    }
};

int run(uint64_t seed, size_t operations, const char* path)
{
    Driver driver(seed, path);
    disk.random.state = ~seed;
    driver.start();
    for (size_t i = 0; i < operations; ++i) {
        driver.operation();
        driver.check_images();
        std::printf("\n");
    }
    disk.active = false;
    driver.frozen.clear();
    check(realm_close(driver.realm.get()), "realm_close");
    std::fprintf(stderr, "%zu files after a crash in %zu commits\n", driver.checked, driver.commits);
    return 0;
}

/// Crashes while the file is made. There is no content to lose, but C++ cannot open some of these files either. So this only
/// prints what happens to each.
int run_create(const char* path)
{
    {
        std::lock_guard lock(disk.mutex);
        disk.path = path;
        disk.synced[path];
        disk.active = true;
    }
    disk.subsets = 30;
    auto realm = open_realm(path);
    check(bool(realm), "realm_open");
    disk.active = false;
    std::printf("\n");
    const auto expected = content(realm.get());
    for (auto& image : disk.images) {
        const auto crash = std::string(path) + ".crash";
        write_file(crash, image.data);
        unlink((crash + ".lock").c_str());
        std::printf("event %zu, %s, %zu bytes:", image.event, image.kind, image.data.size());
        auto copy = open_realm(crash);
        realm_error_t error;
        if (!copy)
            std::printf(" error %d\n", realm_get_last_error(&error) ? int(error.error) : 0);
        else
            std::printf(" %s\n", content(copy.get()) == expected ? "ok" : "WRONG");
        if (copy)
            check(realm_close(copy.get()), "close");
    }
    return 0;
}

/// Makes one call to the system fail, and checks what is there after it. The process can end because of it.
int run_fail(uint64_t seed, size_t operations, const char* path, bool retry)
{
    static const int errors[] = {ENOSPC, EIO, EDQUOT};
    Random random{seed * 7919};
    for (size_t i = 0; i < operations; ++i) {
        unlink(path);
        unlink((std::string(path) + ".lock").c_str());
        const uint64_t run_seed = random.next();
        const size_t before = random.below(6), failing = 1 + random.below(14);
        const int error = errors[random.below(3)];
        std::printf("failure %zu: call %zu gives %s:", i, failing, strerrorname_np(error));
        std::fflush(stdout);
        // What must be in the file: the content of before the operation, or of after it.
        int fds[2];
        check(pipe(fds) == 0, "pipe");
        pid_t child = fork();
        if (child == 0) {
            close(fds[0]);
            auto send = [&](const std::string& text) {
                size_t size = text.size();
                check(::write(fds[1], &size, sizeof(size)) == sizeof(size), "write");
                for (size_t done = 0; done < size;)
                    done += size_t(::write(fds[1], text.data() + done, size - done));
            };
            Driver driver(run_seed, path);
            driver.start();
            disk.failing = SIZE_MAX;
            for (size_t k = 0; k < before; ++k)
                driver.operation();
            {
                std::lock_guard lock(disk.mutex);
                disk.events = 0;
                disk.failing = failing;
                disk.failing_errno = error;
            }
            send(content(driver.realm.get()));
            const auto ids = driver.ids;
            std::printf("\n  the call fails now:");
            check(realm_begin_write(driver.realm.get()), "realm_begin_write");
            for (size_t k = 0, n = 1 + driver.random.below(20); k < n; ++k)
                driver.change();
            const auto changed = content(driver.realm.get());
            send(changed);
            std::fflush(stdout);
            bool ok = realm_commit(driver.realm.get());
            std::printf(" commit %d", ok);
            if (!ok)
                print_error();
            std::fflush(stdout);
            // The realm can still be used after an error.
            if (!ok) {
                std::printf(" writable %d", realm_is_writable(driver.realm.get()));
                if (realm_is_writable(driver.realm.get())) {
                    std::printf(" rollback %d", realm_rollback(driver.realm.get()));
                }
                std::fflush(stdout);
            }
            if (!ok) {
                // When there is room again, the same realm must work.
                driver.ids = ids;
                if (retry && driver.random.one_in(2)) {
                    // The next commit fails too, maybe while it takes back the first one.
                    {
                        std::lock_guard lock(disk.mutex);
                        disk.events = 0;
                        disk.failing = 1 + driver.random.below(12);
                        // This says that a sync worked and does not do it. The process goes on and relies on the syncs between the
                        // numbers and the pages, so it is not for `encrypted-any`.
                        disk.ends_at_failure = driver.random.one_in(2) && !survives_power_cut;
                    }
                    driver.failed_contents.push_back(changed);
                    check(realm_begin_write(driver.realm.get()), "realm_begin_write");
                    driver.change();
                    auto second = content(driver.realm.get());
                    send(second);
                    if (realm_commit(driver.realm.get())) {
                        // What failed did not matter, so the calls after it did their work.
                        std::lock_guard lock(disk.mutex);
                        disk.ends_at_failure = false;
                        disk.sync(path, 0, SIZE_MAX);
                        driver.failed_contents.clear();
                    }
                    else {
                        driver.failed_contents.push_back(second);
                        std::printf(" fails again");
                        print_error();
                        if (realm_is_writable(driver.realm.get()))
                            check(realm_rollback(driver.realm.get()), "realm_rollback");
                        driver.ids = ids;
                    }
                }
                else if (retry) {
                    driver.failed_contents.push_back(changed);
                }
                if (retry) {
                    // From here on, nothing may end the child.
                    send("no more failures");
                    std::lock_guard lock(disk.mutex);
                    disk.failing = 0;
                    disk.ends_at_failure = false;
                    // The crashes before this are the matter of `run`.
                    disk.images.clear();
                    disk.hashes.clear();
                    driver.old_content = content(driver.realm.get());
                }
                for (size_t k = 0; k < 3; ++k) {
                    std::printf("\n  after it, ");
                    driver.operation();
                    if (retry)
                        driver.check_images();
                    std::fflush(stdout);
                }
                send(content(driver.realm.get()));
            }
            std::printf(" close %d", realm_close(driver.realm.get()));
            std::fflush(stdout);
            _exit(ok ? 0 : 3);
        }
        close(fds[1]);
        std::string received;
        char buffer[65536];
        for (ssize_t n; (n = read(fds[0], buffer, sizeof(buffer))) > 0;)
            received.append(buffer, size_t(n));
        close(fds[0]);
        int status = 0;
        check(waitpid(child, &status, 0) == child, "waitpid");
        if (WIFSIGNALED(status))
            std::printf(" signal %d", WTERMSIG(status));
        // After it started, and before the commit, the failing call can end the child.
        std::vector<std::string> contents;
        for (size_t at = 0; at < received.size();) {
            size_t size;
            std::memcpy(&size, received.data() + at, sizeof(size));
            contents.push_back(received.substr(at + sizeof(size), size));
            at += sizeof(size) + size;
        }
        check(contents.size() == 1 || !WIFEXITED(status) || WEXITSTATUS(status) != 1, "the child failed");
        const auto marker = std::find(contents.begin(), contents.end(), "no more failures");
        check(contents.empty() || marker != contents.end() - 1, "the child ended after the failures");
        if (marker != contents.end() || (!retry && contents.size() == 3))
            contents = {contents.back(), contents.back()};
        if (contents.size() < 2) {
            std::printf(" (failed before the commit)\n");
            continue;
        }
        auto realm = open_realm(path);
        if (!realm) {
            std::printf(" cannot be opened:");
            print_error();
            fail("the file is damaged");
        }
        auto actual = content(realm.get());
        const bool committed = WIFEXITED(status) && WEXITSTATUS(status) == 0;
        // The child can also end in the second commit that fails.
        const bool is_old = actual == contents[0] || (contents.size() == 3 && actual == contents[2]);
        std::printf(" has the %s content\n", actual == contents[1] ? "new" : is_old ? "old" : "WRONG");
        check(actual == contents[1] || (!committed && is_old), "the content is wrong");
        check(realm_close(realm.get()), "realm_close");
    }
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
    else if (argc > 1 && std::strcmp(argv[argc - 1], "encrypted-any") == 0) {
        encrypted = survives_power_cut = true;
        --argc;
    }
    if (argc == 5 && std::strcmp(argv[1], "run") == 0)
        return run(std::strtoull(argv[2], nullptr, 10), std::strtoull(argv[3], nullptr, 10), argv[4]);
    if (argc == 5 && std::strcmp(argv[1], "fail") == 0)
        return run_fail(std::strtoull(argv[2], nullptr, 10), std::strtoull(argv[3], nullptr, 10), argv[4], false);
    if (argc == 5 && std::strcmp(argv[1], "retry") == 0)
        return run_fail(std::strtoull(argv[2], nullptr, 10), std::strtoull(argv[3], nullptr, 10), argv[4], true);
    if (argc == 3 && std::strcmp(argv[1], "create") == 0)
        return run_create(argv[2]);
    if (argc == 3 && std::strcmp(argv[1], "dump") == 0) {
        auto realm = open_realm(argv[2]);
        check(bool(realm), "realm_open");
        dump(realm.get());
        return 0;
    }
    std::fprintf(stderr, "usage: run|fail|retry <seed> <operations> <new.realm> [encrypted|encrypted-any]\n"
                         "       create|dump <file.realm> [encrypted]\n");
    return 2;
}
