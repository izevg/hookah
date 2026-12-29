---------------------------- MODULE ClonePipeline ----------------------------
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS WorkLimits, ByteLimits, MinWidth, MinLines, DisplayLimit

RoleOrder == <<1, 2, 3, 4>>
Buckets == 1..4
Scope == << <<"Source", "Rust">>, <<"Source", "Python">>,
            <<"Test", "Rust">>, <<"Test", "Python">> >>
PostingCaps == <<6, 2, 2, 2>>
Files == 1..12
FileBucket(file) == ((file - 1) \div 3) + 1
Cut(file) == IF file = 1 THEN 9 ELSE 10
EligibleCodeLines == (Files \X (0..5)) \ {<<3, 2>>}

Seed(bucket, fileA, startA, fileB, startB, rightMatch, leftMatch, class) ==
    [bucket |-> bucket, fileA |-> fileA, startA |-> startA,
     fileB |-> fileB, startB |-> startB, rightMatch |-> rightMatch,
     leftMatch |-> leftMatch, class |-> class]

\* rightMatch abstracts the number of equal clamped tags from the seed.
\* leftMatch abstracts equality of full-window predecessor signatures.
\* Seed 3 covers a non-code line. Seed 14 uses a shifted relative offset
\* inside the spans of exact seed 1 and belongs to a different match class.
Candidates ==
    <<Seed(1, 1, 0, 2, 0, 8, FALSE, "Exact"),
      Seed(1, 1, 2, 2, 2, 4, FALSE, "Exact"),
      Seed(1, 1, 2, 3, 2, 6, FALSE, "Exact"),
      Seed(1, 1, 8, 2, 6, 4, FALSE, "Exact"),
      Seed(1, 1, 1, 2, 1, 7, TRUE, "Exact"),
      Seed(2, 4, 0, 4, 4, 7, FALSE, "Renamed"),
      Seed(2, 4, 0, 5, 0, 2, FALSE, "Exact"),
      Seed(3, 7, 0, 8, 0, 4, FALSE, "Exact"),
      Seed(3, 7, 0, 9, 0, 4, FALSE, "Exact"),
      Seed(3, 8, 0, 9, 0, 4, FALSE, "Exact"),
      Seed(4, 10, 0, 11, 0, 4, FALSE, "Renamed"),
      Seed(1, 1, 0, 5, 0, 4, FALSE, "Exact"),
      Seed(1, 1, 0, 8, 0, 4, FALSE, "Exact"),
      Seed(1, 1, 2, 2, 3, 4, FALSE, "Renamed")>>

CandidateIds == 1..Len(Candidates)
Canonical == <<1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14>>
DiscoveryOrders ==
    {Canonical, <<14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1>>,
     <<6, 2, 11, 9, 4, 12, 8, 1, 10, 14, 7, 13, 3, 5>>}

Ids(seq) == {seq[i] : i \in 1..Len(seq)}
BucketIds(bucket) ==
    {id \in CandidateIds :
        LET c == Candidates[id]
        IN /\ c.bucket = bucket
           /\ FileBucket(c.fileA) = bucket
           /\ FileBucket(c.fileB) = bucket}
Min(s) == CHOOSE x \in s : \A y \in s : x <= y

Cap(c) == IF c.fileA = c.fileB THEN c.startB - c.startA ELSE c.rightMatch + 1
Reach(c) == Min({c.rightMatch, Cap(c), Cut(c.fileA) - c.startA, Cut(c.fileB) - c.startB})
Span(file, offset, length) == [file |-> file, lo |-> offset, hi |-> offset + length]
Members(c) == {Span(c.fileA, c.startA, Reach(c)), Span(c.fileB, c.startB, Reach(c))}
Position(m) == {<<m.file, i>> : i \in m.lo..(m.hi - 1)}
LineIds(m) == {<<p[1], p[2] \div 2>> : p \in Position(m)}
CodeLines(m) == LineIds(m) \cap EligibleCodeLines

Qualifies(c) ==
    /\ Reach(c) >= MinWidth
    /\ ~(c.startA > 0 /\ c.startB > 0 /\ Reach(c) < Cap(c) /\ c.leftMatch)
    /\ \A m \in Members(c) : Cardinality(CodeLines(m)) >= MinLines

Work(id) == IF Qualifies(Candidates[id]) THEN 1 + (Reach(Candidates[id]) \div 4) ELSE 1
Bytes(id) == IF Qualifies(Candidates[id]) THEN 2 ELSE 1
RECURSIVE Total(_, _)
Total(ids, costs) ==
    IF Len(ids) = 0 THEN 0 ELSE costs[Head(ids)] + Total(Tail(ids), costs)

Inside(child, parent) ==
    child.file = parent.file /\ parent.lo <= child.lo /\ child.hi <= parent.hi

Subsumes(parent, child) ==
    LET p == Candidates[parent]
        c == Candidates[child]
    IN /\ p.bucket = c.bucket
       /\ p.class = c.class
       /\ \A member \in Members(c) :
             \E covering \in Members(p) : Inside(member, covering)

FirstGroup(ids) ==
    LET longest == {id \in ids :
                       \A peer \in ids : Reach(Candidates[id]) >= Reach(Candidates[peer])}
    IN Min(longest)

RECURSIVE Prune(_, _), Display(_)
Prune(todo, retained) ==
    IF todo = {} THEN retained
    ELSE LET id == FirstGroup(todo)
             next == IF \E parent \in retained : Subsumes(parent, id)
                     THEN retained ELSE retained \cup {id}
         IN Prune(todo \ {id}, next)

Display(retained) ==
    IF retained = {} \/ Cardinality(retained) <= DisplayLimit THEN retained
    ELSE Display(retained \ {CHOOSE id \in retained :
        \A peer \in retained : FirstGroup({id, peer}) = peer})

Coverage(pairs) ==
    LET spans == UNION {Members(Candidates[id]) : id \in pairs}
    IN [tokens |-> UNION {Position(m) : m \in spans},
        lines |-> UNION {CodeLines(m) : m \in spans}]

VARIABLES limit, order, reference, permuted
vars == <<limit, order, reference, permuted>>
FailureReasons == {"PostingCap", "WorkBudget", "ByteBudget"}

InitRun ==
    [stage |-> "Scan", slot |-> 1, steps |-> 0,
     status |-> [b \in Buckets |-> "Unrun"],
     charged |-> <<>>, pairs |-> {}, work |-> limit.work, bytes |-> limit.bytes,
     truncated |-> FALSE, covered |-> [b \in Buckets |-> Coverage({})],
     retained |-> [b \in Buckets |-> {}], shown |-> [b \in Buckets |-> {}]]

Init ==
    /\ limit \in [work : WorkLimits, bytes : ByteLimits]
    /\ order \in DiscoveryOrders
    /\ reference = InitRun
    /\ permuted = InitRun

CloseBucket(r, bucket, result) ==
    [r EXCEPT !.slot = @ + 1, !.status[bucket] = result,
              !.truncated = @ \/ result \in FailureReasons]

ScanBucket(r, discovery) ==
    LET bucket == RoleOrder[r.slot]
        postings == BucketIds(bucket) \cap Ids(discovery)
        todo == postings \ Ids(r.charged)
    IN IF Cardinality(postings) > PostingCaps[bucket]
       THEN CloseBucket(r, bucket, "PostingCap")
       ELSE IF todo = {} THEN CloseBucket(r, bucket, "Complete")
       ELSE LET id == Min(todo)
            IN IF Work(id) > r.work THEN CloseBucket(r, bucket, "WorkBudget")
               ELSE IF Bytes(id) > r.bytes THEN CloseBucket(r, bucket, "ByteBudget")
               ELSE [r EXCEPT !.status[bucket] = "Running",
                              !.work = @ - Work(id), !.bytes = @ - Bytes(id),
                              !.charged = Append(@, id),
                              !.pairs = IF Qualifies(Candidates[id]) THEN @ \cup {id} ELSE @]

Advance(r, discovery) ==
    LET next ==
        IF r.stage = "Scan" /\ r.slot <= Len(RoleOrder) THEN
            ScanBucket(r, discovery)
        ELSE IF r.stage = "Scan" /\ r.slot > Len(RoleOrder) THEN
            [r EXCEPT !.stage = "Cover"]
        ELSE IF r.stage = "Cover" THEN
            [r EXCEPT !.stage = "Prune",
                      !.covered = [b \in Buckets |-> Coverage(r.pairs \cap BucketIds(b))]]
        ELSE
            LET kept == [b \in Buckets |-> Prune(r.pairs \cap BucketIds(b), {})]
            IN [r EXCEPT !.stage = "Done", !.retained = kept,
                        !.shown = [b \in Buckets |-> Display(kept[b])]]
    IN [next EXCEPT !.steps = @ + 1]

Next ==
    \/ /\ reference.stage # "Done"
       /\ reference' = Advance(reference, Canonical)
       /\ UNCHANGED <<limit, order, permuted>>
    \/ /\ permuted.stage # "Done"
       /\ permuted' = Advance(permuted, order)
       /\ UNCHANGED <<limit, order, reference>>
    \/ /\ reference.stage = "Done" /\ permuted.stage = "Done"
       /\ UNCHANGED vars

Spec == Init /\ [][Next]_vars
Runs == {reference, permuted}

\* C1: Charge and report only the current scope, in production-first order,
\* and close every bucket before leaving Scan.
C1 ==
    \A r \in Runs :
        /\ \A id \in Ids(r.charged) :
             LET bucket == Candidates[id].bucket
             IN /\ r.status[bucket] # "Unrun"
                /\ \A m \in Members(Candidates[id]) : FileBucket(m.file) = bucket
        /\ \A b \in Buckets :
             (Scope[b][1] = "Test" /\ r.status[b] # "Unrun") =>
               \A prod \in Buckets :
                 Scope[prod][1] = "Source" => r.status[prod] \notin {"Unrun", "Running"}
        /\ \A b \in Buckets :
             (BucketIds(b) \subseteq Ids(r.charged) /\ r.slot > b) =>
                r.status[b] = "Complete"
        /\ \A b \in Buckets :
             r.status[b] = "Complete" => BucketIds(b) \subseteq Ids(r.charged)
        /\ (r.stage \in {"Cover", "Prune", "Done"} =>
              /\ r.slot > Len(RoleOrder)
              /\ \A b \in Buckets :
                   /\ r.status[b] \notin {"Unrun", "Running"}
                   /\ r.status[b] \in ({"Complete"} \cup FailureReasons))

\* C2: Every discarded subsumed group has one retained parent for all members.
C2 ==
    \A r \in Runs :
        r.stage = "Done" =>
          \A b \in Buckets :
            LET kept == r.retained[b]
                emitted == r.pairs \cap BucketIds(b)
            IN /\ kept \subseteq emitted
               /\ \A p, q \in kept : p # q => ~Subsumes(p, q)
               /\ \A id \in emitted \ kept :
                   \E p \in kept :
                      /\ Candidates[p].class = Candidates[id].class
                      /\ \A child \in Members(Candidates[id]) :
                           \E parent \in Members(Candidates[p]) : Inside(child, parent)

ExpectedTokens(ids) ==
    UNION {
        LET c == Candidates[id]
            len == Reach(c)
        IN {<<c.fileA, i>> : i \in c.startA..(c.startA + len - 1)}
           \cup {<<c.fileB, i>> : i \in c.startB..(c.startB + len - 1)}
        : id \in ids
    }

ExpectedLines(ids) ==
    {<<pt[1], pt[2] \div 2>> : pt \in ExpectedTokens(ids)} \cap EligibleCodeLines

\* C3: Once published, coverage remains the exact union of all qualified pair members.
C3 ==
    \A r \in Runs :
        r.stage \in {"Prune", "Done"} =>
          \A b \in Buckets :
            LET qualified == {id \in Ids(r.charged) \cap BucketIds(b) :
                                Qualifies(Candidates[id])}
            IN /\ r.covered[b].tokens = ExpectedTokens(qualified)
               /\ r.covered[b].lines = ExpectedLines(qualified)
               /\ r.covered[b].lines \subseteq EligibleCodeLines
               /\ r.shown[b] \subseteq r.retained[b]
               /\ Cardinality(r.shown[b]) <= DisplayLimit

\* C4: Self-composed runs agree at every equal step and at completion.
C4 ==
    /\ (reference.steps = permuted.steps => reference = permuted)
    /\ (reference.stage = "Done" /\ permuted.stage = "Done" => reference = permuted)
    /\ \A r \in Runs :
         /\ r.truncated = (\E b \in Buckets : r.status[b] \in FailureReasons)
         /\ r.work = limit.work - Total(r.charged, [id \in CandidateIds |-> Work(id)])
         /\ r.bytes = limit.bytes - Total(r.charged, [id \in CandidateIds |-> Bytes(id)])
         /\ r.work >= 0 /\ r.bytes >= 0
         /\ Cardinality(Ids(r.charged)) = Len(r.charged)
         /\ \A id \in r.pairs :
              LET c == Candidates[id]
              IN /\ id \in Ids(r.charged)
                 /\ Qualifies(c)
                 /\ \A m \in Members(c) : 0 <= m.lo /\ m.lo < m.hi /\ m.hi <= Cut(m.file)
                 /\ (c.fileA = c.fileB => c.startA + Reach(c) <= c.startB)
=============================================================================
