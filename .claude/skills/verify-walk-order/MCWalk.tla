------------------------------ MODULE MCWalk ------------------------------
(* The trees the configs check. Each config picks one tree, a worker      *)
(* count and the channel's bound; see SKILL.md for what each one covers.  *)
EXTENDS Walk

\* No links of folders with more than one hard link: trees A to D.
NoDirs == {}

\* Tree A: a streamed root whose first flush leaves a stat job that finds a
\* directory, and whose end lists a skipped one; a directory read whole
\* that leaves one stat job (closed by its last part); a plain one.
DirsA == 0 .. 3
SkipA == {3}
ChunksA ==
    0 :> << [dirs |-> {1}, stats |-> << {2} >>],
            [dirs |-> {3}, stats |-> << >>] >>
 @@ 1 :> << [dirs |-> {},  stats |-> << {} >>] >>
 @@ 2 :> << [dirs |-> {},  stats |-> << >>] >>
 @@ 3 :> << >>

\* Tree B: a streamed directory below the root whose flush and end each
\* leave a stat job, so its read and two stat jobs race to close it, and the
\* first stat job finds a subdirectory.
DirsB == 0 .. 2
SkipB == {}
ChunksB ==
    0 :> << [dirs |-> {1}, stats |-> << >>] >>
 @@ 1 :> << [dirs |-> {},  stats |-> << {2} >>],
            [dirs |-> {},  stats |-> << {} >>] >>
 @@ 2 :> << [dirs |-> {},  stats |-> << >>] >>

\* Tree C: a root read whole that lists one directory: with three workers,
\* the root's read is stolen from the injector, wakes a second worker, which
\* steals the subdirectory's read and wakes a third.
DirsC == 0 .. 1
SkipC == {}
ChunksC ==
    0 :> << [dirs |-> {1}, stats |-> << >>] >>
 @@ 1 :> << [dirs |-> {},  stats |-> << >>] >>

\* Tree D: as C with a second subdirectory, so all three workers can hold a
\* job at once (threewide: about 88 million states, a few minutes).
DirsD == 0 .. 2
SkipD == {}
ChunksD ==
    0 :> << [dirs |-> {1, 2}, stats |-> << >>] >>
 @@ 1 :> << [dirs |-> {},     stats |-> << >>] >>
 @@ 2 :> << [dirs |-> {},     stats |-> << >>] >>

\* Tree E: folders with more than one hard link (HFS+). The root lists dirs
\* 1 and 2, links that wait with no job; the first Finished reads dir 1 and
\* lists dir 2, a later link. Dir 1's read leaves a stat job that finds dir 3,
\* a link that waits for the second Finished, which reads it.
DirsE == 0 .. 3
SkipE == {}
ParkE == {1, 2, 3}
LinkedE == {2}
ChunksE ==
    0 :> << [dirs |-> {1, 2}, stats |-> << >>] >>
 @@ 1 :> << [dirs |-> {},     stats |-> << {3} >>] >>
 @@ 2 :> << >>
 @@ 3 :> << [dirs |-> {},     stats |-> << >>] >>
=============================================================================
