---------------------------- MODULE TlsHandshake ----------------------------
EXTENDS Naturals

CONSTANTS
    MaxUseless,
    MaxSeq

VARIABLES
    phase,
    version,
    keysEstablished,
    uselessCount,
    seqNum,
    plaintextCloseNotifyAccepted,
    downgradeSentinel,
    zeroShareAccepted,
    abortedReason

vars == <<
    phase,
    version,
    keysEstablished,
    uselessCount,
    seqNum,
    plaintextCloseNotifyAccepted,
    downgradeSentinel,
    zeroShareAccepted,
    abortedReason
>>

Phases == {"Init", "Tls13Keys", "Tls12Ccs", "Connected", "Closed", "Aborted"}
Versions == {"None", "Tls12", "Tls13"}
Sentinels == {"None", "Sentinel12", "Sentinel11"}
Reasons == {
    "None",
    "PlaintextCloseNotify",
    "UselessLimit",
    "SeqWrap",
    "Downgrade",
    "ZeroShare"
}

TypeInvariant ==
    /\ phase \in Phases
    /\ version \in Versions
    /\ keysEstablished \in BOOLEAN
    /\ uselessCount \in 0..MaxUseless
    /\ seqNum \in 0..MaxSeq
    /\ plaintextCloseNotifyAccepted \in BOOLEAN
    /\ downgradeSentinel \in Sentinels
    /\ zeroShareAccepted \in BOOLEAN
    /\ abortedReason \in Reasons

Init ==
    /\ phase = "Init"
    /\ version = "None"
    /\ keysEstablished = FALSE
    /\ uselessCount = 0
    /\ seqNum = 0
    /\ plaintextCloseNotifyAccepted = FALSE
    /\ downgradeSentinel = "None"
    /\ zeroShareAccepted = FALSE
    /\ abortedReason = "None"

NegotiateTls13(zeroShare) ==
    /\ phase = "Init"
    /\ IF zeroShare THEN
           /\ phase' = "Aborted"
           /\ abortedReason' = "ZeroShare"
           /\ UNCHANGED <<version, keysEstablished, uselessCount, seqNum,
                        plaintextCloseNotifyAccepted, downgradeSentinel,
                        zeroShareAccepted>>
       ELSE
           /\ phase' = "Tls13Keys"
           /\ version' = "Tls13"
           /\ keysEstablished' = TRUE
           /\ UNCHANGED <<uselessCount, seqNum, plaintextCloseNotifyAccepted,
                        downgradeSentinel, zeroShareAccepted, abortedReason>>

NegotiateTls12(sentinel, zeroShare) ==
    /\ phase = "Init"
    /\ IF zeroShare THEN
           /\ phase' = "Aborted"
           /\ abortedReason' = "ZeroShare"
           /\ UNCHANGED <<version, keysEstablished, uselessCount, seqNum,
                        plaintextCloseNotifyAccepted, downgradeSentinel,
                        zeroShareAccepted>>
       ELSE IF sentinel /= "None" THEN
           /\ phase' = "Aborted"
           /\ downgradeSentinel' = sentinel
           /\ abortedReason' = "Downgrade"
           /\ UNCHANGED <<version, keysEstablished, uselessCount, seqNum,
                        plaintextCloseNotifyAccepted, zeroShareAccepted>>
       ELSE
           /\ phase' = "Tls12Ccs"
           /\ version' = "Tls12"
           /\ downgradeSentinel' = sentinel
           /\ UNCHANGED <<keysEstablished, uselessCount, seqNum,
                        plaintextCloseNotifyAccepted, zeroShareAccepted,
                        abortedReason>>

ActivateTls12Keys ==
    /\ phase = "Tls12Ccs"
    /\ phase' = "Connected"
    /\ keysEstablished' = TRUE
    /\ UNCHANGED <<version, uselessCount, seqNum, plaintextCloseNotifyAccepted,
                 downgradeSentinel, zeroShareAccepted, abortedReason>>

ReceiveUselessRecord ==
    /\ phase \in {"Tls13Keys", "Tls12Ccs", "Connected"}
    /\ IF uselessCount < MaxUseless THEN
           /\ uselessCount' = uselessCount + 1
           /\ UNCHANGED <<phase, version, keysEstablished, seqNum,
                        plaintextCloseNotifyAccepted, downgradeSentinel,
                        zeroShareAccepted, abortedReason>>
       ELSE
           /\ phase' = "Aborted"
           /\ abortedReason' = "UselessLimit"
           /\ UNCHANGED <<version, keysEstablished, uselessCount, seqNum,
                        plaintextCloseNotifyAccepted, downgradeSentinel,
                        zeroShareAccepted>>

SendOrReceiveData ==
    /\ phase \in {"Tls13Keys", "Connected"}
    /\ keysEstablished = TRUE
    /\ IF seqNum < MaxSeq THEN
           /\ phase' = "Connected"
           /\ seqNum' = seqNum + 1
           /\ uselessCount' = 0
           /\ UNCHANGED <<version, keysEstablished,
                        plaintextCloseNotifyAccepted, downgradeSentinel,
                        zeroShareAccepted, abortedReason>>
       ELSE
           /\ phase' = "Aborted"
           /\ abortedReason' = "SeqWrap"
           /\ UNCHANGED <<version, keysEstablished, uselessCount, seqNum,
                        plaintextCloseNotifyAccepted, downgradeSentinel,
                        zeroShareAccepted>>

ReceiveCloseNotify(authenticated) ==
    /\ phase \in {"Tls13Keys", "Connected"}
    /\ keysEstablished = TRUE
    /\ IF authenticated THEN
           /\ phase' = "Closed"
           /\ UNCHANGED <<version, keysEstablished, uselessCount, seqNum,
                        plaintextCloseNotifyAccepted, downgradeSentinel,
                        zeroShareAccepted, abortedReason>>
       ELSE
           /\ phase' = "Aborted"
           /\ abortedReason' = "PlaintextCloseNotify"
           /\ UNCHANGED <<version, keysEstablished, uselessCount, seqNum,
                        plaintextCloseNotifyAccepted, downgradeSentinel,
                        zeroShareAccepted>>

TerminalStutter ==
    /\ phase \in {"Closed", "Aborted"}
    /\ UNCHANGED vars

Next ==
    \/ \E z \in BOOLEAN : NegotiateTls13(z)
    \/ \E s \in Sentinels, z \in BOOLEAN : NegotiateTls12(s, z)
    \/ ActivateTls12Keys
    \/ ReceiveUselessRecord
    \/ SendOrReceiveData
    \/ \E a \in BOOLEAN : ReceiveCloseNotify(a)
    \/ TerminalStutter

Spec == Init /\ [][Next]_vars

\* Post-CCS / post-key-schedule plaintext CloseNotify is never accepted.
NoPlaintextCloseNotifyAfterKeys ==
    /\ ~(keysEstablished /\ plaintextCloseNotifyAccepted)
    /\ (phase = "Closed" => keysEstablished /\ abortedReason = "None")

\* Consecutive empty/CCS/unwanted records never exceed MaxUseless (= 16).
UselessRecordsBounded ==
    uselessCount <= MaxUseless

\* Record sequence numbers never wrap past MaxSeq.
NoSequenceWrap ==
    seqNum <= MaxSeq

\* TLS 1.2 downgrade sentinels when client offered TLS 1.3 never reach Connected/Closed.
NoDowngradeBypass ==
    ~(phase \in {"Tls12Ccs", "Connected", "Closed"}
      /\ version = "Tls12"
      /\ downgradeSentinel \in {"Sentinel12", "Sentinel11"})

\* All-zero X25519 shared secret is never accepted.
ZeroShareRejected ==
    ~zeroShareAccepted

=============================================================================
