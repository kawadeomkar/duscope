### Changed

- The viewer's list titles its time column `newest`, and the sort that orders the siblings and the list by it is `newest` in the panes' titles (`by newest`), the key line (`s sort newest`) and `?`, where both said `modified`: the column and the sort read the newest change anywhere under an entry (the envelope's `max_mtime`), which for a folder is not when the folder itself was modified. The selected pane's `modified` row, the entry's own time, keeps its name.

### Fixed

- The viewer's `?` names the sorts by the words the panes show (`size name newest count`), where it said `date` for a sort no pane calls so.
- In the viewer's facts (`i`) of a basic scan, the hint keeps its flag whole: `basic · rerun with --attrs full` where it fits, else `basic · --attrs full`, where 80×24 and 120×40 cut it to `rerun with --attrs …` and `rerun with --a…`.
- The viewer's facts of a folder the scan did not enter and recorded no reason for say `not entered`, or `not entered (automount)` for an automount point the scan listed and did not mount, where they said `not entered (mount_point)`, a reason no scan gives.
- The viewer's mode row writes the kind of a symbolic link, a pipe, a socket and a device as `ls -l` does (`l`, `p`, `s`, `c`, `b`), where it wrote `-` for each.
- The viewer's times say their zone: `2026-10-21 23:14Z`, in UTC as before, in the selected pane, the facts and the list. The facts' `scanned` row gives the time and a new `took` row how long the scan ran, so the time is whole in the right column at 110 to 139 columns.
- The viewer's `?` draws its second column in a pane too short for a whole column, each column cut at the pane's last row, where only the first column showed.
- The viewer's list keeps its time column while the name has 14 columns beside it, as its arithmetic meant to, where it dropped the column once the name would have had fewer than 17.
