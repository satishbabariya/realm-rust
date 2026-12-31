# realm-rust

The comparison of [nmdb](https://github.com/satishbabariya/nmdb) with [Realm Core](https://github.com/realm/realm-core) 14.14. The engine of nmdb began here as
a translation of Realm Core from C++ to Rust, and it still has to write the same files.

**To use the database, go to [nmdb](https://github.com/satishbabariya/nmdb).** This repository is only for checking it.

Realm Core in C++ and Realm Core with its engine replaced by that of nmdb do the same work, and their files must be the same, byte for byte, except
for bytes that nothing uses. `make verify` checks that. It runs on x86-64 and ARM for each change here, and for each change of nmdb.

- `nmdb/` is the repository nmdb, as a submodule.
- `crates/realm-capi` has the `realm_*` functions of Realm Core's C API on top of that engine. They are only for the comparison.
- `upstream/` is Realm Core itself, as a submodule, without changes.
- `harness/` and `migration/` have the work that both do, and the checks.

[CLAUDE.md](CLAUDE.md) explains the method and the commands, and [migration/JOURNAL.md](migration/JOURNAL.md) has what was learned on the way.

```
git clone --recurse-submodules https://github.com/satishbabariya/realm-rust
cd realm-rust
make corpus     # old files, for the check that both can open them
make verify     # the whole comparison, which builds Realm Core first
```

This is an independent project: MongoDB, the owner of Realm, does not make, endorse or support it. "Realm" is a trademark of MongoDB, Inc.

## License

Apache License 2.0, as Realm Core. See [LICENSE](LICENSE), [NOTICE](NOTICE) and [THIRD-PARTY-NOTICES](THIRD-PARTY-NOTICES).
