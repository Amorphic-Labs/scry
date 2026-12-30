// queuetool reads and edits one persistent-queue file of the OpenTelemetry collector's
// file_storage extension, in the format of the collector and bbolt versions go.mod pins. Run it
// only while the collector is stopped: it opens the file with a 1 s lock timeout and fails if
// the collector holds it.
//
//	queuetool show   <file>                  metadata (qmv0) and every item key with its size
//	queuetool dump   <file> <index>          the item as OTLP JSON on stdout
//	queuetool remove <file> <index> <backup> write the item's raw bytes to <backup>, then delete
//	                                         its key and drop it from the dispatched list, in
//	                                         one transaction, as the queue's own onDone does
package main

import (
	"errors"
	"fmt"
	"os"
	"slices"
	"strconv"
	"strings"
	"time"

	"go.etcd.io/bbolt"
	"go.opentelemetry.io/collector/pdata/plog"
	"go.opentelemetry.io/collector/pdata/pmetric"
	"go.opentelemetry.io/collector/pdata/ptrace"
	"go.opentelemetry.io/collector/pdata/xpdata/request"
	"google.golang.org/protobuf/encoding/protowire"
)

var bucket = []byte("default")

const metadataKey = "qmv0"

// meta mirrors PersistentMetadata (exporterhelper/internal/queue/meta.proto at v0.164.0).
type meta struct {
	itemsSize, bytesSize  int64
	readIndex, writeIndex uint64
	dispatched            []uint64
}

func parseMeta(b []byte) (meta, error) {
	var m meta
	for len(b) > 0 {
		num, typ, n := protowire.ConsumeTag(b)
		if n < 0 {
			return m, protowire.ParseError(n)
		}
		b = b[n:]
		switch {
		case typ == protowire.Fixed64Type:
			v, n := protowire.ConsumeFixed64(b)
			if n < 0 {
				return m, protowire.ParseError(n)
			}
			b = b[n:]
			switch num {
			case 1:
				m.itemsSize = int64(v)
			case 2:
				m.bytesSize = int64(v)
			case 3:
				m.readIndex = v
			case 4:
				m.writeIndex = v
			case 5:
				m.dispatched = append(m.dispatched, v)
			}
		case typ == protowire.BytesType && num == 5:
			packed, n := protowire.ConsumeBytes(b)
			if n < 0 {
				return m, protowire.ParseError(n)
			}
			b = b[n:]
			for len(packed) > 0 {
				v, k := protowire.ConsumeFixed64(packed)
				if k < 0 {
					return m, protowire.ParseError(k)
				}
				m.dispatched = append(m.dispatched, v)
				packed = packed[k:]
			}
		default:
			return m, fmt.Errorf("unexpected field %d type %d in %s", num, typ, metadataKey)
		}
	}
	return m, nil
}

func (m meta) marshal() []byte {
	var b []byte
	for _, f := range []struct {
		num protowire.Number
		v   uint64
	}{{1, uint64(m.itemsSize)}, {2, uint64(m.bytesSize)}, {3, m.readIndex}, {4, m.writeIndex}} {
		if f.v != 0 {
			b = protowire.AppendTag(b, f.num, protowire.Fixed64Type)
			b = protowire.AppendFixed64(b, f.v)
		}
	}
	if len(m.dispatched) > 0 {
		var packed []byte
		for _, v := range m.dispatched {
			packed = protowire.AppendFixed64(packed, v)
		}
		b = protowire.AppendTag(b, 5, protowire.BytesType)
		b = protowire.AppendBytes(b, packed)
	}
	return b
}

func open(path string, readOnly bool) (*bbolt.DB, error) {
	return bbolt.Open(path, 0o600, &bbolt.Options{
		Timeout:        time.Second,
		ReadOnly:       readOnly,
		NoFreelistSync: true,
		FreelistType:   bbolt.FreelistMapType,
	})
}

// defaultBucket is the queue's one bucket, which holds every item and the metadata.
func defaultBucket(tx *bbolt.Tx) (*bbolt.Bucket, error) {
	b := tx.Bucket(bucket)
	if b == nil {
		return nil, errors.New("no bucket \"default\"")
	}
	return b, nil
}

func show(path string) error {
	db, err := open(path, true)
	if err != nil {
		return err
	}
	defer db.Close()
	return db.View(func(tx *bbolt.Tx) error {
		b, err := defaultBucket(tx)
		if err != nil {
			return err
		}
		m, err := parseMeta(b.Get([]byte(metadataKey)))
		if err != nil {
			return err
		}
		fmt.Printf("read_index=%d write_index=%d items_size=%d bytes_size=%d dispatched=%v\n",
			m.readIndex, m.writeIndex, m.itemsSize, m.bytesSize, m.dispatched)
		var keys []uint64
		err = b.ForEach(func(k, v []byte) error {
			if i, err := strconv.ParseUint(string(k), 10, 64); err == nil {
				keys = append(keys, i)
			} else {
				fmt.Printf("key %q (%d bytes)\n", k, len(v))
			}
			return nil
		})
		slices.Sort(keys)
		for _, i := range keys {
			state := "queued"
			if slices.Contains(m.dispatched, i) {
				state = "dispatched"
			}
			fmt.Printf("item %d: %d bytes, %s\n", i, len(b.Get([]byte(strconv.FormatUint(i, 10)))), state)
		}
		return err
	})
}

func dump(path, key string) error {
	db, err := open(path, true)
	if err != nil {
		return err
	}
	defer db.Close()
	return db.View(func(tx *bbolt.Tx) error {
		b, err := defaultBucket(tx)
		if err != nil {
			return err
		}
		v := b.Get([]byte(key))
		if v == nil {
			return fmt.Errorf("no item %s", key)
		}
		var out []byte
		switch {
		case strings.HasSuffix(path, "_logs"):
			_, ld, err := request.UnmarshalLogs(v)
			if err != nil {
				return err
			}
			out, err = (&plog.JSONMarshaler{}).MarshalLogs(ld)
			if err != nil {
				return err
			}
		case strings.HasSuffix(path, "_traces"):
			_, td, err := request.UnmarshalTraces(v)
			if err != nil {
				return err
			}
			out, err = (&ptrace.JSONMarshaler{}).MarshalTraces(td)
			if err != nil {
				return err
			}
		case strings.HasSuffix(path, "_metrics"):
			_, md, err := request.UnmarshalMetrics(v)
			if err != nil {
				return err
			}
			out, err = (&pmetric.JSONMarshaler{}).MarshalMetrics(md)
			if err != nil {
				return err
			}
		default:
			return errors.New("file name must end in _logs, _traces or _metrics")
		}
		_, err = os.Stdout.Write(append(out, '\n'))
		return err
	})
}

func remove(path, key, backup string) error {
	index, err := strconv.ParseUint(key, 10, 64)
	if err != nil {
		return err
	}
	// A writable open creates a missing file, which would leave an empty queue file behind.
	if _, err := os.Stat(path); err != nil {
		return err
	}
	db, err := open(path, false)
	if err != nil {
		return err
	}
	defer db.Close()
	return db.Update(func(tx *bbolt.Tx) error {
		b, err := defaultBucket(tx)
		if err != nil {
			return err
		}
		v := b.Get([]byte(key))
		if v == nil {
			return fmt.Errorf("no item %s", key)
		}
		m, err := parseMeta(b.Get([]byte(metadataKey)))
		if err != nil {
			return err
		}
		if !slices.Contains(m.dispatched, index) {
			return fmt.Errorf("item %s is not dispatched (dispatched %v): stop the collector while it retries the request",
				key, m.dispatched)
		}
		if err := os.WriteFile(backup, v, 0o600); err != nil {
			return err
		}
		kept := m.dispatched[:0]
		for _, d := range m.dispatched {
			if d != index {
				kept = append(kept, d)
			}
		}
		m.dispatched = kept
		if err := b.Put([]byte(metadataKey), m.marshal()); err != nil {
			return err
		}
		return b.Delete([]byte(key))
	})
}

func main() {
	var err error
	switch {
	case len(os.Args) == 3 && os.Args[1] == "show":
		err = show(os.Args[2])
	case len(os.Args) == 4 && os.Args[1] == "dump":
		err = dump(os.Args[2], os.Args[3])
	case len(os.Args) == 5 && os.Args[1] == "remove":
		err = remove(os.Args[2], os.Args[3], os.Args[4])
	default:
		err = errors.New("usage: queuetool show <file> | dump <file> <index> | remove <file> <index> <backup>")
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, "queuetool:", err)
		os.Exit(1)
	}
}
