-- The records M3's other metrics leave out because their source was at fault (../source-faults.sql):
-- the torn lines, with their files as a note, and the source read failures. A torn line is lost, but
-- the harness lost it. The SDK reader's next good poll reads what the failed ones left, but a reader
-- that stays broken would otherwise look like a harness nobody uses.
WITH faults AS (
-- {source_faults}
)
SELECT if(metric = 'M3 torn lines', 'normalize', 'capture'), metric, stream, toString(count()) AS fault_count, fault_count, '24h'
FROM faults GROUP BY metric, stream
UNION ALL
SELECT 'note', metric, stream, concat('half-written by the harness in ', arrayStringConcat(arraySort(groupUniqArray(file)), ', ')), '', 'normalize'
FROM faults WHERE metric = 'M3 torn lines' GROUP BY metric, stream
