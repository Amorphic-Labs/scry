# K2, undeclared fields: the fields extra-field-paths.sql read that no inventory declares, of those
# it read. awk -F'\t' -f undeclared-fields.awk declared-fields.tsv <fields>
# The rest are known: declared gaps, and fields declared since their rows were written.
/^#/ { next }

FNR == NR { declared[$1 FS $2 FS $3] = $0; next }

{ total[$1]++; undeclared[$1] += !is_declared(declared[$2 FS $3 FS $4], $5) }

END { for (label in total) print "normalize\tK2 undeclared fields\t" label "\t" undeclared[label] "\t" total[label] "\t7d" }

# Whether one of the paths on a kind's line of declared-fields.tsv covers `path`.
function is_declared(line, path,    paths, i) {
    for (i = split(line, paths); i > 3; i--) {
        if (paths[i] == "*" || paths[i] == path || paths[i] == path "=") return 1
        if (index(path, paths[i]) == 1 && substr(path, length(paths[i]) + 1) ~ /^[.[]/) return 1
    }
    return 0
}
