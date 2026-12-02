import io, sys
svc = sys.argv[1]
p = 'services/%s/src/store/mod.rs' % svc
s = io.open(p, encoding='utf-8').read()
old = '''#[cfg(any(test, feature = "test-kit"))]
pub mod in_memory;
'''
assert s.count(old) == 1, 'cfg block'
s = s.replace(old, '''/// Compiled unconditionally: CI never passes `--features test-kit`, so the
/// store contract suite must be reachable from the default test build.
/// No production code path references it.
pub mod in_memory;
''')
io.open(p, 'w', encoding='utf-8', newline='').write(s)
p = 'services/%s/Cargo.toml' % svc
s = io.open(p, encoding='utf-8').read()
n = s.count('\nrequired-features = ["test-kit"]')
assert n == 2, n
io.open(p, 'w', encoding='utf-8', newline='').write(s.replace('\nrequired-features = ["test-kit"]', ''))
print(svc, 'ungated')
