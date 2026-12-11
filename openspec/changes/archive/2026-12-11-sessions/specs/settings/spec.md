# Spec Delta

## ADDED Requirements

### Requirement: Projects section resolves with an empty default
The settings SHALL carry a `projects.roots` list of filesystem paths
declaring where projects may be created. With no `projects` section or
empty `roots`, the list SHALL resolve to empty — meaning no project path
is authorizable — and startup SHALL still succeed (sessions remain
usable; only project creation refuses). Each entry SHALL be an absolute
path, normalized of trailing separators for comparison purposes;
existence of the named directory SHALL NOT be required at resolution.

#### Scenario: Default is empty and startable
- **WHEN** settings contain no projects section
- **THEN** resolution succeeds with an empty roots list and the server
  starts normally

#### Scenario: Declared roots resolve as given
- **WHEN** the config file declares `projects.roots = ["/srv/work"]`
- **THEN** the resolved value contains exactly that path and the
  `volhv settings` surface displays it

### Requirement: Projects roots validation fails fast with key-named errors
A `projects.roots` entry that is not a string, not an absolute path, is
an empty string, or duplicates another entry after normalization SHALL
abort startup naming the dotted key and index without echoing the
offending value — the same fail-fast posture and message discipline as
other sections.

#### Scenario: Relative root refused at startup
- **WHEN** the config declares `projects.roots = ["work/stuff"]`
- **THEN** startup fails with an error naming `projects.roots[0]`
  without echoing the value
