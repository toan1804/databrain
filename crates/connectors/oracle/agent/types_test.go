package main

import (
	"context"
	"database/sql"
	"database/sql/driver"
	"encoding/binary"
	"errors"
	"io"
	"math"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/sijms/go-ora/v2/configurations"
	"github.com/sijms/go-ora/v2/network"
)

// ---------------------------------------------------------------- a fake driver

// fakeCol is a column as go-ora reports it: its type name and, for
// NUMBER, its precision and scale (ok: reported at all).
type fakeCol struct {
	name, typ string
	p, s      int64
	ok        bool
}

var (
	fakeMu     sync.Mutex
	fakeTables = map[string]fakeTable{}
)

type fakeTable struct {
	cols []fakeCol
	rows [][]driver.Value
}

type fakeDriver struct{}
type fakeConn struct{}
type fakeRows struct {
	t fakeTable
	i int
}

func (fakeDriver) Open(string) (driver.Conn, error)  { return fakeConn{}, nil }
func (fakeConn) Prepare(string) (driver.Stmt, error) { return nil, errors.New("not used") }
func (fakeConn) Close() error                        { return nil }
func (fakeConn) Begin() (driver.Tx, error)           { return nil, errors.New("not used") }
func (fakeConn) QueryContext(_ context.Context, q string, _ []driver.NamedValue) (driver.Rows, error) {
	fakeMu.Lock()
	defer fakeMu.Unlock()
	return &fakeRows{t: fakeTables[q]}, nil
}
func (r *fakeRows) Columns() []string {
	out := make([]string, len(r.t.cols))
	for i, c := range r.t.cols {
		out[i] = c.name
	}
	return out
}
func (r *fakeRows) Close() error { return nil }
func (r *fakeRows) Next(dest []driver.Value) error {
	if r.i >= len(r.t.rows) {
		return io.EOF
	}
	copy(dest, r.t.rows[r.i])
	r.i++
	return nil
}
func (r *fakeRows) ColumnTypeDatabaseTypeName(i int) string { return r.t.cols[i].typ }
func (r *fakeRows) ColumnTypePrecisionScale(i int) (int64, int64, bool) {
	c := r.t.cols[i]
	return c.p, c.s, c.ok
}

var registerFake sync.Once

// fakeQuery runs q on the fake driver, which answers with t.
func fakeQuery(t *testing.T, q string, table fakeTable) *sql.Rows {
	t.Helper()
	registerFake.Do(func() { sql.Register("databrain-fake", fakeDriver{}) })
	fakeMu.Lock()
	fakeTables[q] = table
	fakeMu.Unlock()
	db, err := sql.Open("databrain-fake", "")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = db.Close() })
	rows, err := db.Query(q)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = rows.Close() })
	return rows
}

// columnsOf maps each fake column as the helper's query does.
func columnsOf(t *testing.T, cols ...fakeCol) []column {
	t.Helper()
	cts, err := fakeQuery(t, t.Name(), fakeTable{cols: cols}).ColumnTypes()
	if err != nil {
		t.Fatal(err)
	}
	out := make([]column, len(cts))
	for i, ct := range cts {
		out[i] = colType(ct)
	}
	return out
}

// ---------------------------------------------------------------- colType / dest

// Each Oracle type as go-ora names it: the DataBrain type and the type
// shown (the same rules as the Instant Client driver, types.rs).
func TestColumnTypes(t *testing.T) {
	cases := []struct {
		col         fakeCol
		typ, dbType string
		destType    string
	}{
		{fakeCol{typ: "NUMBER", p: 10, s: 0, ok: true}, "int64", "NUMBER(10,0)", "*sql.NullInt64"},
		{fakeCol{typ: "NUMBER", p: 18, s: 0, ok: true}, "int64", "NUMBER(18,0)", "*sql.NullInt64"},
		// Past 18 digits, a scale, or no precision: exact text.
		{fakeCol{typ: "NUMBER", p: 19, s: 0, ok: true}, "utf8", "NUMBER(19,0)", "*sql.NullString"},
		{fakeCol{typ: "NUMBER", p: 10, s: 2, ok: true}, "utf8", "NUMBER(10,2)", "*sql.NullString"},
		{fakeCol{typ: "NUMBER", p: 0, s: 0, ok: true}, "utf8", "NUMBER", "*sql.NullString"},
		{fakeCol{typ: "NUMBER", p: 38, s: 255, ok: true}, "utf8", "NUMBER", "*sql.NullString"},
		{fakeCol{typ: "NUMBER", p: 0, s: -127, ok: true}, "utf8", "NUMBER", "*sql.NullString"},
		{fakeCol{typ: "NUMBER"}, "utf8", "NUMBER", "*sql.NullString"},
		{fakeCol{typ: "INTEGER", p: 9, s: 0, ok: true}, "int64", "NUMBER(9,0)", "*sql.NullInt64"},
		{fakeCol{typ: "IBFLOAT"}, "float64", "BINARY_FLOAT", "*sql.NullFloat64"},
		{fakeCol{typ: "IBDOUBLE"}, "float64", "BINARY_DOUBLE", "*sql.NullFloat64"},
		{fakeCol{typ: "BINARY_DOUBLE"}, "float64", "BINARY_DOUBLE", "*sql.NullFloat64"},
		{fakeCol{typ: "DATE"}, "timestamp", "DATE", "*sql.NullTime"},
		{fakeCol{typ: "TIMESTAMPDTY"}, "timestamp", "TIMESTAMPDTY", "*sql.NullTime"},
		{fakeCol{typ: "TIMESTAMPTZ_DTY"}, "timestamptz", "TIMESTAMPTZ_DTY", "*sql.NullTime"},
		{fakeCol{typ: "TIMESTAMPLTZ_DTY"}, "timestamptz", "TIMESTAMPLTZ_DTY", "*sql.NullTime"},
		{fakeCol{typ: "TIMESTAMP WITH TIME ZONE"}, "timestamptz", "TIMESTAMP WITH TIME ZONE", "*sql.NullTime"},
		{fakeCol{typ: "RAW"}, "binary", "RAW", "*[]uint8"},
		// BLOBs fetched inline come as LONG RAW: named as declared.
		{fakeCol{typ: "LongRaw"}, "binary", "BLOB", "*[]uint8"},
		{fakeCol{typ: "OCIBlobLocator"}, "binary", "BLOB", "*[]uint8"},
		{fakeCol{typ: "LongVarChar"}, "utf8", "CLOB", "*interface {}"},
		{fakeCol{typ: "OCIClobLocator"}, "utf8", "CLOB", "*interface {}"},
		{fakeCol{typ: "OCIFileLocator"}, "utf8", "BFILE", "*interface {}"},
		{fakeCol{typ: "BOOLEAN"}, "bool", "BOOLEAN", "*sql.NullBool"},
		{fakeCol{typ: "NCHAR"}, "utf8", "NCHAR", "*interface {}"},
		{fakeCol{typ: "XMLType"}, "utf8", "XMLTYPE", "*interface {}"},
	}
	for i := range cases {
		cases[i].col.name = "C"
	}
	cols := make([]fakeCol, len(cases))
	for i, c := range cases {
		cols[i] = c.col
	}
	got := columnsOf(t, cols...)
	for i, c := range cases {
		g := got[i]
		if g.Name != "C" || g.Type != c.typ || g.DbType != c.dbType {
			t.Errorf("%+v: got %+v, want type %s shown as %s", c.col, g, c.typ, c.dbType)
		}
		if d := typeName(dest(g)); d != c.destType {
			t.Errorf("%+v: scanned into %s, want %s", c.col, d, c.destType)
		}
	}
}

func typeName(v any) string {
	switch v.(type) {
	case *sql.NullInt64:
		return "*sql.NullInt64"
	case *sql.NullFloat64:
		return "*sql.NullFloat64"
	case *sql.NullString:
		return "*sql.NullString"
	case *sql.NullTime:
		return "*sql.NullTime"
	case *sql.NullBool:
		return "*sql.NullBool"
	case *[]byte:
		return "*[]uint8"
	case *any:
		return "*interface {}"
	}
	return "?"
}

// ---------------------------------------------------------------- values

// A row as the helper encodes it (scanned into dest, then value): the
// tag of each value and its payload.
func TestValuesAreEncodedByColumnType(t *testing.T) {
	east := time.FixedZone("+02", 2*3600)
	cols := []fakeCol{
		{name: "I", typ: "NUMBER", p: 10, s: 0, ok: true},
		{name: "F", typ: "IBDOUBLE"},
		{name: "N", typ: "NUMBER", p: 38, s: 2, ok: true},
		{name: "D", typ: "DATE"},
		{name: "TZ", typ: "TIMESTAMPTZ_DTY"},
		{name: "B", typ: "RAW"},
		{name: "OK", typ: "BOOLEAN"},
		{name: "S", typ: "NCHAR"},
	}
	when := time.Date(2024, 1, 2, 3, 4, 5, 123456789, east)
	row := []driver.Value{int64(-42), 2.5, "12345678901234567890123.45", when, when, []byte{0xff, 0}, true, "ünï"}
	null := make([]driver.Value, len(cols))
	rows := fakeQuery(t, t.Name(), fakeTable{cols: cols, rows: [][]driver.Value{row, null}})
	cts, _ := rows.ColumnTypes()
	cs := make([]column, len(cts))
	ds := make([]any, len(cts))
	for i, ct := range cts {
		cs[i] = colType(ct)
		ds[i] = dest(cs[i])
	}
	if !rows.Next() {
		t.Fatal("no row")
	}
	if err := rows.Scan(ds...); err != nil {
		t.Fatal(err)
	}
	enc1 := func(i int) []byte {
		var e enc
		e.value(cs[i], ds[i])
		return e.b
	}
	u64 := func(b []byte) int64 { return int64(binary.LittleEndian.Uint64(b)) }
	if b := enc1(0); b[0] != 1 || u64(b[1:]) != -42 {
		t.Errorf("int: %v", b)
	}
	if b := enc1(1); b[0] != 2 || math.Float64frombits(uint64(u64(b[1:]))) != 2.5 {
		t.Errorf("float: %v", b)
	}
	if b := enc1(2); b[0] != 3 || string(b[5:]) != "12345678901234567890123.45" {
		t.Errorf("exact number: %v", b)
	}
	// A DATE / TIMESTAMP is its wall time (the zone left out); a zoned one its instant.
	if b := enc1(3); b[0] != 5 || u64(b[1:]) != time.Date(2024, 1, 2, 3, 4, 5, 123456000, time.UTC).UnixMicro() {
		t.Errorf("timestamp: %v", b)
	}
	if b := enc1(4); b[0] != 6 || u64(b[1:]) != time.Date(2024, 1, 2, 1, 4, 5, 123456000, time.UTC).UnixMicro() {
		t.Errorf("timestamptz: %v", b)
	}
	if b := enc1(5); b[0] != 4 || binary.LittleEndian.Uint32(b[1:]) != 2 || b[5] != 0xff || b[6] != 0 {
		t.Errorf("binary: %v", b)
	}
	if b := enc1(6); b[0] != 7 || b[1] != 1 {
		t.Errorf("bool: %v", b)
	}
	if b := enc1(7); b[0] != 3 || string(b[5:]) != "ünï" {
		t.Errorf("text: %v", b)
	}
	// text: the same values as catalog text.
	want := []string{"-42", "2.5", "12345678901234567890123.45", "2024-01-02 03:04:05", "2024-01-02 01:04:05", "\xff\x00", "true", "ünï"}
	for i := range cs {
		if s := text(cs[i], ds[i]); s == nil || *s != want[i] {
			t.Errorf("text of %s: %v, want %q", cs[i].Name, s, want[i])
		}
	}
	// NULLs: tag 0 for every type, and no text.
	if !rows.Next() {
		t.Fatal("no NULL row")
	}
	for i := range ds {
		ds[i] = dest(cs[i])
	}
	if err := rows.Scan(ds...); err != nil {
		t.Fatal(err)
	}
	for i := range cs {
		if b := enc1(i); len(b) != 1 || b[0] != 0 {
			t.Errorf("NULL %s: %v", cs[i].Name, b)
		}
		if s := text(cs[i], ds[i]); s != nil {
			t.Errorf("NULL %s as text: %q", cs[i].Name, *s)
		}
	}
}

// Values scanned as `any` (CLOB, NCHAR, XMLTYPE text, BFILE…).
func TestOtherValuesAreText(t *testing.T) {
	c := column{Type: "utf8"}
	str := func(v any) string {
		var e enc
		e.anyValue(v)
		if e.b[0] != 3 {
			t.Fatalf("%v: tag %d", v, e.b[0])
		}
		return string(e.b[5:])
	}
	if s := str("x"); s != "x" {
		t.Error(s)
	}
	if s := str([]byte("<a/>")); s != "<a/>" {
		t.Error(s)
	}
	if s := str(time.Date(2024, 1, 2, 3, 4, 5, 500000000, time.UTC)); s != "2024-01-02 03:04:05.5" {
		t.Error(s)
	}
	if s := str(int64(7)); s != "7" {
		t.Error(s)
	}
	var e enc
	e.anyValue(nil)
	if len(e.b) != 1 || e.b[0] != 0 {
		t.Errorf("nil: %v", e.b)
	}
	var v any = "y"
	if s := text(c, &v); s == nil || *s != "y" {
		t.Errorf("text: %v", s)
	}
}

// wallMicros: the date and time a value shows, as if it were UTC (the
// helper's DATE / TIMESTAMP), before 1970 and before year 1 too.
func TestWallMicros(t *testing.T) {
	west := time.FixedZone("-05:30", -(5*3600 + 1800))
	cases := []struct {
		t    time.Time
		want int64
	}{
		{time.Date(1970, 1, 1, 0, 0, 0, 0, time.UTC), 0},
		{time.Date(1970, 1, 1, 0, 0, 0, 0, west), 0},
		{time.Date(1969, 12, 31, 23, 59, 59, 250000000, west), -750000},
		{time.Date(2024, 1, 2, 3, 4, 5, 123456789, west), time.Date(2024, 1, 2, 3, 4, 5, 123456000, time.UTC).UnixMicro()},
		{time.Date(-44, 3, 15, 0, 0, 0, 0, time.UTC), time.Date(-44, 3, 15, 0, 0, 0, 0, time.UTC).UnixMicro()},
	}
	for _, c := range cases {
		if got := wallMicros(c.t); got != c.want {
			t.Errorf("%v: %d, want %d", c.t, got, c.want)
		}
	}
	// Same as the Rust side's days_from_civil for year -44 (astronomical): 44 BC labels match.
	if d := time.Date(-44, 3, 15, 0, 0, 0, 0, time.UTC).Unix() / 86400; d != -735_525 {
		t.Errorf("days of -0044-03-15: %d", d)
	}
}

// ---------------------------------------------------------------- password change

type closer struct {
	err    error
	closed int
}

func (c *closer) Close() error {
	c.closed++
	return c.err
}

func withSignIn(t *testing.T, f func(ctx context.Context, cfg *configurations.ConnectionConfig) (io.Closer, error)) {
	old := signIn
	signIn = f
	t.Cleanup(func() { signIn = old })
}

// Signed in with the new password set: changed, even when signing out
// fails afterwards (the app must save the new password).
func TestAPasswordChangeThatSignsInSucceedsEvenIfSignOutFails(t *testing.T) {
	c := &closer{err: errors.New("connection reset by peer")}
	var seen *configurations.ConnectionConfig
	withSignIn(t, func(_ context.Context, cfg *configurations.ConnectionConfig) (io.Closer, error) {
		seen = cfg
		return c, nil
	})
	err := changePassword(context.Background(), &request{Host: "db", Service: "S", User: "u", Password: "Old_pw_1", NewPassword: "New'pw_2"})
	if err != nil {
		t.Fatalf("a failed sign-out after the change: %v", err)
	}
	if c.closed != 1 {
		t.Errorf("signed out %d times", c.closed)
	}
	if seen == nil || seen.NewPassword != "New'pw_2" || seen.Password != "Old_pw_1" || !strings.EqualFold(seen.UserID, "u") {
		t.Errorf("signed in with %+v", seen)
	}
}

// A wrong current password: Oracle's ORA-01017 comes back as it is (the
// app reports the code), and nothing is closed or changed.
func TestAPasswordChangeWithAWrongPasswordIsRefused(t *testing.T) {
	withSignIn(t, func(context.Context, *configurations.ConnectionConfig) (io.Closer, error) {
		return nil, &network.OracleError{ErrCode: 1017, ErrMsg: "ORA-01017: invalid credential or not authorized; logon denied"}
	})
	err := changePassword(context.Background(), &request{Host: "db", Service: "S", User: "u", Password: "Wrong_pw_9", NewPassword: "New_pw_2"})
	var oe *network.OracleError
	if !errors.As(err, &oe) || oe.ErrCode != 1017 {
		t.Fatalf("got %v", err)
	}
	if m := errReply(1, err); m["code"] != "ORA-01017" {
		t.Errorf("reply: %v", m)
	}
}

func TestAPasswordChangeNeedsANewPassword(t *testing.T) {
	withSignIn(t, func(context.Context, *configurations.ConnectionConfig) (io.Closer, error) {
		t.Error("signed in without a new password")
		return &closer{}, nil
	})
	if err := changePassword(context.Background(), &request{Host: "db", Service: "S", User: "u", Password: "p"}); err == nil {
		t.Fatal("no error")
	}
}

// A sign-in that fails (nothing listening, a host that doesn't resolve, a
// bad port, a TNS alias not found, a damaged descriptor) never says the
// password, however it is written: the URL go-ora is given holds it, and
// Go's URL errors quote their URL.
func TestFailedSignInsNeverSayThePassword(t *testing.T) {
	passwords := []string{"pw-SECRET", "p%zz-SECRET", "p w-SECRET", "p@ss:/?#-SECRET", "p\"'()=-SECRET", "p%-SECRET"}
	connect := []string{
		"",
		"(DESCRIPTION=(ADDRESS=(HOST=127.0.0.1)(PORT=1))(CONNECT_DATA=(SERVICE_NAME=S)))",
		"(DESCRIPTION=(ADDRESS=(HOST=127.0.0.1)(PORT=x)))",
		"(bad",
		"127.0.0.1:1/S",
		"127.0.0.1:x/S",
		"nosuchalias",
		"nosuch.invalid:1521/S",
	}
	for _, pw := range passwords {
		for _, cs := range connect {
			r := &request{Host: "127.0.0.1", Port: 1, Service: "S", User: "u", Password: pw, ConnectString: cs}
			ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
			err := (&session{}).connect(ctx, r)
			cancel()
			if err == nil {
				t.Fatalf("%q %q: connected", pw, cs)
			}
			if strings.Contains(err.Error(), "SECRET") {
				t.Errorf("connect, password %q, connect string %q: %v", pw, cs, err)
			}
			r.NewPassword = "new-SECRET"
			if err := changePassword(context.Background(), r); err == nil || strings.Contains(err.Error(), "SECRET") {
				t.Errorf("change, password %q, connect string %q: %v", pw, cs, err)
			}
		}
	}
}
