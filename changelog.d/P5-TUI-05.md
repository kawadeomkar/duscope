### Fixed

- The viewer gives a file whose bytes count at another hard link or clone no share of its folder, as the map and `tree` do: the list, the siblings, the largest files and the selected pane gave it the share of its whole size, so one folder's shares added up to more than 100%. It is marked `uncharged` and sorts by what its folder counts for it, and the viewer picks the file it opens on by the same figure.
- Under `--color-by folder --pool-files` the panes colour a file of the root as the map and the legend colour its tile; they gave it the largest folder's colour.
