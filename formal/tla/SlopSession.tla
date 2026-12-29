----------------------------- MODULE SlopSession -----------------------------
EXTENDS Integers, Sequences

CONSTANT MaxGeneration

Workers == {1, 2}
Home == <<"root-a", "session-a">>
Keys == {Home, <<"root-b", "session-a">>, <<"root-a", "session-b">>}
Files == 1..2
IntendedEpoch == <<0, 0>>
NoOwner == [key |-> <<>>, generation |-> 0]
NoTicket == [owner |-> NoOwner, reads |-> <<>>]

BaselineMetrics == {9, 15}

VARIABLES baseMetric, focus, switched, epoch, baseline, ticket, observation
vars == <<baseMetric, focus, switched, epoch, baseline, ticket, observation>>

Payload(version, reads) ==
    [version |-> version, reads |-> reads, scope |-> "Source",
     policy |-> "Default", metric |-> baseMetric]

EmptyBaseline ==
    [status |-> "Absent", lease |-> NoOwner, publisher |-> NoOwner,
     payload |-> Payload(0, <<>>)]

Defaults ==
    [mode |-> "Block", enabled |-> TRUE, eligible |-> TRUE, waived |-> FALSE,
     touched |-> TRUE, scope |-> "Source", policy |-> "Default"]

Configs ==
    {Defaults,
     [Defaults EXCEPT !.mode = "Off"],
     [Defaults EXCEPT !.mode = "Warn"],
     [Defaults EXCEPT !.waived = TRUE],
     [Defaults EXCEPT !.touched = FALSE],
     [Defaults EXCEPT !.eligible = FALSE],
     [Defaults EXCEPT !.enabled = FALSE],
     [Defaults EXCEPT !.scope = "Test"],
     [Defaults EXCEPT !.policy = "Other"]}

CurrentKinds == {"Complete", "Partial", "Ambiguous"}
CurrentMetric ==
    IF baseMetric = 9 THEN 9 + 3 * (epoch[1] + epoch[2])
    ELSE 15 - 3 * epoch[1] + 3 * epoch[2]

Current(kind) ==
    [version |-> 2, kind |-> kind, metric |-> CurrentMetric]

Init ==
    /\ baseMetric \in BaselineMetrics
    /\ focus = <<>>
    /\ switched = FALSE
    /\ epoch = IntendedEpoch
    /\ baseline = EmptyBaseline
    /\ ticket = [w \in Workers |-> NoTicket]
    /\ observation = <<>>

SessionStart ==
    /\ focus = <<>>
    /\ focus' = Home
    /\ observation' = <<>>
    /\ UNCHANGED <<baseMetric, switched, epoch, baseline, ticket>>

\* One replacement context reuses the slot. The per-key generation may repeat.
SwitchContext(key) ==
    /\ focus = Home
    /\ ~switched
    /\ baseline.status = "InProgress"
    /\ key \in Keys \ {Home}
    /\ focus' = key
    /\ switched' = TRUE
    /\ baseline' = EmptyBaseline
    /\ observation' = <<>>
    /\ UNCHANGED <<baseMetric, epoch, ticket>>

Edit(file) ==
    /\ epoch[file] = 0
    /\ epoch' = [epoch EXCEPT ![file] = 1]
    /\ observation' = <<>>
    /\ UNCHANGED <<baseMetric, focus, switched, baseline, ticket>>

Claim(w) ==
    /\ focus \in Keys
    /\ baseline.status \in {"Absent", "Stale"}
    /\ baseline.lease.generation < MaxGeneration
    /\ ticket[w] = NoTicket
    /\ LET lease == [key |-> focus, generation |-> baseline.lease.generation + 1]
       IN /\ baseline' = [EmptyBaseline EXCEPT !.status = "InProgress", !.lease = lease]
          /\ ticket' = [ticket EXCEPT ![w] = [owner |-> lease, reads |-> <<>>]]
    /\ observation' = <<>>
    /\ UNCHANGED <<baseMetric, focus, switched, epoch>>

Read(w) ==
    /\ ticket[w] # NoTicket
    /\ Len(ticket[w].reads) < Len(epoch)
    /\ LET file == Len(ticket[w].reads) + 1
       IN ticket' = [ticket EXCEPT ![w].reads = Append(@, epoch[file])]
    /\ UNCHANGED <<baseMetric, focus, switched, epoch, baseline, observation>>

OwnsSlot(w) ==
    /\ baseline.status = "InProgress"
    /\ ticket[w].owner.key = focus
    /\ ticket[w].owner.generation = baseline.lease.generation

Publish(w) ==
    /\ ticket[w] # NoTicket
    /\ Len(ticket[w].reads) = Len(epoch)
    /\ IF OwnsSlot(w)
       THEN IF ticket[w].reads = IntendedEpoch
            THEN baseline' = [baseline EXCEPT !.status = "Ready",
                                              !.publisher = ticket[w].owner,
                                              !.payload = Payload(2, ticket[w].reads)]
            ELSE baseline' = [baseline EXCEPT !.status = "Failed"]
       ELSE UNCHANGED baseline
    /\ ticket' = [ticket EXCEPT ![w] = NoTicket]
    /\ observation' = <<>>
    /\ UNCHANGED <<baseMetric, focus, switched, epoch>>

Timeout ==
    /\ baseline.status = "InProgress"
    /\ baseline' = [baseline EXCEPT !.status = "Stale"]
    /\ observation' = <<>>
    /\ UNCHANGED <<baseMetric, focus, switched, epoch, ticket>>

Fail ==
    /\ baseline.status = "InProgress"
    /\ baseline' = [baseline EXCEPT !.status = "Failed"]
    /\ observation' = <<>>
    /\ UNCHANGED <<baseMetric, focus, switched, epoch, ticket>>

LoadLegacy ==
    /\ focus \in Keys
    /\ baseline.status = "Absent"
    /\ baseline' = [EmptyBaseline EXCEPT !.status = "Legacy",
                       !.payload = Payload(1, IntendedEpoch)]
    /\ observation' = <<>>
    /\ UNCHANGED <<baseMetric, focus, switched, epoch, ticket>>

ComparisonReason(snapshot, evidence, config) ==
    IF snapshot.status \notin {"Ready", "Legacy"} THEN snapshot.status
    ELSE IF snapshot.payload.version # evidence.version THEN "Schema"
    ELSE IF snapshot.payload.scope # config.scope THEN "Scope"
    ELSE IF snapshot.payload.policy # config.policy THEN "Policy"
    ELSE IF evidence.kind # "Complete" THEN evidence.kind
    ELSE "Comparable"

StopResult(snapshot, evidence, config, attempt) ==
    LET reason == ComparisonReason(snapshot, evidence, config)
        comparable == reason = "Comparable" /\ config.mode # "Off"
        regression == IF comparable
                      THEN evidence.metric > 10 /\ evidence.metric > snapshot.payload.metric
                      ELSE FALSE
        active == regression /\ config.enabled /\ config.eligible /\ config.touched /\ ~config.waived
    IN [ compared |-> comparable,
         reason |-> IF config.mode = "Off" THEN "Silent" ELSE reason,
         verdict |-> IF active THEN config.mode ELSE "Pass" ]

\* A repeated Stop independently evaluates the same inputs with a new attempt number.
Stop(config, kind) ==
    LET input == [snapshot |-> baseline, evidence |-> Current(kind), config |-> config]
        first == IF observation = <<>> THEN TRUE ELSE observation[1].input # input
        result == StopResult(baseline, input.evidence, config, IF first THEN 1 ELSE 2)
    IN /\ first => observation = <<>>
       /\ observation' =
           <<[input |-> input, result |-> result,
              prior |-> IF first THEN <<>> ELSE <<observation[1].result>>]>>
       /\ UNCHANGED <<baseMetric, focus, switched, epoch, baseline, ticket>>

Settle == Timeout \/ Fail \/ \E w \in Workers : Read(w) \/ Publish(w)

ClearStop ==
    /\ observation # <<>>
    /\ observation' = <<>>
    /\ UNCHANGED <<baseMetric, focus, switched, epoch, baseline, ticket>>

Next ==
    \/ SessionStart
    \/ \E key \in Keys : SwitchContext(key)
    \/ \E file \in Files : Edit(file)
    \/ \E w \in Workers : Claim(w)
    \/ Settle
    \/ LoadLegacy
    \/ ClearStop
    \/ \E config \in Configs, kind \in CurrentKinds : Stop(config, kind)

Spec == Init /\ [][Next]_vars /\ WF_vars(Settle)
ClaimSettles == (baseline.status = "InProgress") ~> (baseline.status # "InProgress")

BeforeEdit == baseline.payload.reads = IntendedEpoch

\* S1: Missing and incompatible inputs have an observable reason in active modes.
S1 ==
    IF observation = <<>> THEN TRUE
    ELSE LET s == observation[1].input.snapshot
             e == observation[1].input.evidence
             c == observation[1].input.config
             r == observation[1].result
             expected == IF c.mode = "Off" THEN "Silent"
                         ELSE IF s.status = "Legacy" THEN "Schema"
                         ELSE IF s.status # "Ready" THEN s.status
                         ELSE IF s.payload.scope # c.scope THEN "Scope"
                         ELSE IF s.payload.policy # c.policy THEN "Policy"
                         ELSE IF e.kind # "Complete" THEN e.kind
                         ELSE "Comparable"
         IN /\ r.reason = expected
            /\ (expected # "Comparable" => r.verdict = "Pass" /\ ~r.compared)

\* S2: A visible v2 snapshot carries one complete publication and its exact fence.
S2 ==
    IF baseline.status = "Ready"
    THEN /\ baseline.lease.key = focus
         /\ baseline.publisher = baseline.lease
         /\ baseline.lease.generation \in 1..MaxGeneration
         /\ baseline.payload.version = 2
         /\ BeforeEdit
    ELSE baseline.publisher = NoOwner

\* S3: A numeric comparison requires the complete, matching v2 envelope.
S3 ==
    IF observation = <<>> THEN TRUE
    ELSE LET s == observation[1].input.snapshot
             e == observation[1].input.evidence
             c == observation[1].input.config
         IN observation[1].result.compared =
             (c.mode # "Off" /\ s.status = "Ready" /\ s.payload.version = 2
               /\ e.version = 2 /\ s.payload.scope = c.scope
               /\ s.payload.policy = c.policy /\ e.kind = "Complete")

\* S4: Check both re-execution and the decision table for the recorded inputs.
MaxExcess(x) == IF x > 10 THEN x - 10 ELSE 0

S4 ==
    IF observation = <<>> THEN TRUE
    ELSE LET s == observation[1].input.snapshot
             e == observation[1].input.evidence
             c == observation[1].input.config
             r == observation[1].result
             canAct == r.compared /\ c.enabled /\ c.eligible /\ c.touched /\ ~c.waived
             grew == MaxExcess(e.metric) > MaxExcess(s.payload.metric)
             expected == IF canAct /\ grew THEN c.mode ELSE "Pass"
         IN /\ r.verdict = expected
            /\ (observation[1].prior # <<>> => observation[1].prior = <<r>>)

=============================================================================
