# Grades metric rows into cells:
# awk -v day_start=<hour> -f grade.awk thresholds.tsv grey.tsv accepted.tsv expected.tsv fact-streams.tsv rows.tsv
#
# A row is stage, metric, stream, numerator, denominator and window, tab-separated; a row whose
# window is an hour (2026-11-07T05) is that hour of its metric. The hours of a green 7-day share
# from day_start on, the first of the last 24, are also graded together, and it takes their colour
# when that is worse. A cell is a stream at a stage, coloured by the worst of its metrics: grey or
# accepted only when every metric of it is, not graded only when none is graded. Prints a line per
# cell and per metric: the stage's position, stage, stream, `cell` or `metric`, metric, colour,
# numerator, denominator, percent, window and a note (a grey metric's source or an accepted metric's
# reason, the last 24 hours' reading, failing hours, or why it reads not graded or not used), then
# the summary reading. A metric fact-streams.tsv names reads not graded when the stream its fact
# comes from isn't set up, with that stream's reason. A cell's line names the metric that set its
# colour, with that metric's reading. An expected cell with no reading but grey or accepted ones has
# no metric: it reads not used when its harness (the stream's name up to its first dot) wrote no
# session log in the 7 days (a `use` row of `7d` with a numerator of 0), since nothing can grade it;
# not graded when its stream isn't set up on the install (a `setup` row, whose metric is the
# reason), and when its harness wrote none during the window (a `use` row of `24h` with a numerator
# of 0), since a harness nobody runs sends nothing; otherwise red, "no records". A harness with no
# `use` row, as scry's own streams, is always used. A `note` row's fourth field joins its metric's
# note. A metric with no threshold fails the run.
BEGIN {
    FS = OFS = "\t"
    split("capture|raw store|normalize|link|derived|api read|page", stages, "|")
    for (i in stages) position[stages[i]] = i
    severity["grey"] = 0; severity["accepted"] = 0; severity["not graded"] = 1; severity["green"] = 2; severity["yellow"] = 3; severity["red"] = 4
}

/^#/ || /^$/ { next }

FILENAME == ARGV[1] { direction[$1] = $2; green[$1] = $3; yellow[$1] = $4; next }

FILENAME == ARGV[2] || FILENAME == ARGV[3] {
    exemption[$1 SUBSEP $3 SUBSEP $2] = $4; exempt_colour[$1 SUBSEP $3 SUBSEP $2] = FILENAME == ARGV[2] ? "grey" : "accepted"; next
}

FILENAME == ARGV[4] { is_expected[$1 SUBSEP $2] = 1; next }

FILENAME == ARGV[5] { fact_stream[$1 SUBSEP $3 SUBSEP $2] = $4; fact_metric[$2] = 1; next }

$1 == "setup" { setup_reason[$3] = $2; next }

$1 == "unavailable" && $2 == "unlinked span_of" {
    row_note["link", $3, $2] = "sampling usage unavailable for " $4 " of " $5 " spans"
    next
}

$1 == "excluded" {
    row_note[$6, $3, $2] = "excluded " $4 " " $5
    next
}

$1 == "note" {
    row_note[$6, $3, $2] = $4
    next
}

$1 == "use" && $6 == "7d" {
    if ($4 == 0) idle_week[$3] = "no " $3 " session log in the 7 days"
    next
}

$1 == "use" {
    if ($4 == 0) {
        if ($5 == 0) idle_window[$3] = "no " $3 " session log since the window's start"
        else if ($3 == "codex" || $3 == "claude-code") idle_window[$3] = $3 " sessions began or resumed after the window closed"
        else idle_window[$3] = $3 " sessions began after the window closed"
    }
    next
}

{
    if (!($2 in direction)) { print "grade.awk: no threshold for metric " $2 > "/dev/stderr"; has_unknown_metric = 1; exit 1 }
    metric = $1 SUBSEP $3 SUBSEP $2
    if ($6 ~ /^[0-9][0-9][0-9][0-9]-/) {
        if ($6 >= day_start) { day_numerator[metric] += $4; day_denominator[metric] += $5 }
        # An hour under 100 records is too thin to colour its window.
        if ($5 < 100) next
        colour = colour_of($2, $4, $5)
        if (colour == "green") next
        hours[metric, colour]++
        # Queries return hours in no fixed order. Show the first hour at the worst grade.
        if (severity[colour] > severity[worst_hour[metric]] || (colour == worst_hour[metric] && $6 < worst_hour_at[metric])) {
            worst_hour[metric] = colour; worst_hour_at[metric] = $6
            hour_reading[metric] = reading_of($2, $4, $5)
        }
        next
    }
    numerator[metric] = $4; denominator[metric] = $5; window[metric] = $6
}

END {
    if (has_unknown_metric) exit 1
    for (name in fact_metric) if (!(name in direction)) { print "grade.awk: fact-streams.tsv names " name ", which has no threshold" > "/dev/stderr"; exit 1 }
    # A grey or accepted metric shows whether or not a query read it.
    for (metric in exemption) if (!(metric in numerator)) { numerator[metric] = "-"; denominator[metric] = "-"; window[metric] = "-" }
    for (metric in numerator) {
        split(metric, key, SUBSEP)
        note = ""
        if (metric in exemption) { colour = exempt_colour[metric]; note = exemption[metric] }
        # A fact that can't arrive leaves its metric ungraded, not red.
        else if (fact_stream[metric] in setup_reason) { colour = "not graded"; note = fact_stream[metric] " " setup_reason[fact_stream[metric]] }
        else {
            colour = colour_of(key[3], numerator[metric], denominator[metric])
            # Six good days would hide a share that broke on the last one. C3's hours can hold one
            # session twice, but its week is green only when every session is.
            if (colour == "green" && window[metric] == "7d" && direction[key[3]] ~ /^(min|max|match)$/) {
                day_colour = colour_of(key[3], day_numerator[metric], day_denominator[metric])
                if (severity[day_colour] > severity[colour]) {
                    colour = day_colour
                    note = "last 24 hours: " reading_of(key[3], day_numerator[metric], day_denominator[metric])
                }
            }
            # S1: a graded metric takes its worst hour's colour when that hour is worse.
            if (colour != "not graded" && metric in worst_hour) {
                if (severity[worst_hour[metric]] > severity[colour]) colour = worst_hour[metric]
                note = joined(note, sprintf("hours: %d red, %d yellow; first %s at %sZ: %s", hours[metric, "red"], hours[metric, "yellow"],
                    worst_hour[metric], worst_hour_at[metric], hour_reading[metric]))
            }
        }
        if (metric in row_note) note = joined(note, row_note[metric])
        reading = key[3] OFS colour OFS numerator[metric] OFS denominator[metric] OFS percent(key[3], numerator[metric], denominator[metric]) OFS window[metric] OFS note
        reading = reading OFS reading_of(key[3], numerator[metric], denominator[metric])
        print position[key[1]], key[1], key[2], "metric", reading
        # The cell takes its worst metric's reading; of equals, the first by name.
        cell = key[1] SUBSEP key[2]
        if (!(metric in exemption)) has_reading[cell] = 1
        if (!(cell in cell_colour) || severity[colour] > severity[cell_colour[cell]] \
            || (severity[colour] == severity[cell_colour[cell]] && key[3] < cell_metric[cell])) {
            cell_colour[cell] = colour; cell_metric[cell] = key[3]; cell_reading[cell] = reading
        }
    }
    for (cell in is_expected) {
        if (cell in has_reading) continue
        split(cell, key, SUBSEP)
        harness = harness_of(key[2])
        if (harness in idle_week) { colour = "not used"; note = idle_week[harness] }
        else if (key[2] in setup_reason) { colour = "not graded"; note = setup_reason[key[2]] }
        else if (harness in idle_window) { colour = "not graded"; note = idle_window[harness] }
        else { colour = "red"; note = "no records" }
        cell_reading[cell] = "-" OFS colour OFS "-" OFS "-" OFS "-" OFS "-" OFS note OFS "-"
    }
    for (cell in cell_reading) {
        split(cell, key, SUBSEP)
        print position[key[1]], key[1], key[2], "cell", cell_reading[cell]
    }
}

# A count or a p95 read over nothing can't be read; a share or a p95 under 100 records is too few
# to grade. A count under 100 is too few to grade green, but one dropped record is a defect however
# few were read, and so is a record matched against nothing, such as one counted with no raw record.
function colour_of(metric, n, d,    p) {
    if (d == 0 && direction[metric] ~ /^(count|p95)$/) return "red"
    if (d == 0 && n > 0 && direction[metric] == "match") return "red"
    if (direction[metric] != "count" && d < 100) return "not graded"
    if (direction[metric] ~ /^(count|p95)$/) {
        if (n <= green[metric]) return d < 100 ? "not graded" : "green"
        return (yellow[metric] == "-" || n <= yellow[metric]) ? "yellow" : "red"
    }
    p = 100 * n / d
    if (direction[metric] == "min") return p >= green[metric] ? "green" : p >= yellow[metric] ? "yellow" : "red"
    # A share that should be exactly 100% is as far off over it as under it.
    if (direction[metric] == "match") p = p > 100 ? p - 100 : 100 - p
    return p <= green[metric] ? "green" : p <= yellow[metric] ? "yellow" : "red"
}

function percent(metric, n, d) {
    return (direction[metric] ~ /^(min|max|match)$/ && d > 0) ? sprintf("%.2f%%", 100 * n / d) : "-"
}

function reading_of(metric, n, d,    p) {
    if (direction[metric] == "p95") return d == 0 ? "no readings" : n " over " d " records"
    p = percent(metric, n, d)
    return n " of " d (p == "-" ? "" : " (" p ")")
}

function joined(note, more) {
    return note (note == "" ? "" : "; ") more
}

function harness_of(stream,    part) {
    split(stream, part, ".")
    return part[1]
}
