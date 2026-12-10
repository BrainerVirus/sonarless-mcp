package native

import (
	"encoding/json"
	"fmt"
	"math"
	"strconv"
	"strings"
)

// args reads tool arguments with the same leniency and messages as
// upstream's Tool.Arguments.
type args map[string]any

// failure is a tool error whose text is shown as is (upstream Tool.Result.failure).
type failure string

func (f failure) Error() string { return string(f) }

// invalidArg is a bad argument; upstream reports it through the generic
// "An error occurred during the tool execution: " prefix.
type invalidArg string

func (e invalidArg) Error() string { return string(e) }

func missing(name string) error { return invalidArg("Missing required argument: " + name) }

func parseArgs(raw json.RawMessage) (args, error) {
	a := args{}
	if len(raw) == 0 || string(raw) == "null" {
		return a, nil
	}
	dec := json.NewDecoder(strings.NewReader(string(raw)))
	dec.UseNumber()
	if err := dec.Decode(&a); err != nil {
		return nil, err
	}
	return a, nil
}

// valueOf is Java's String.valueOf for a decoded JSON value.
func valueOf(v any) string {
	switch x := v.(type) {
	case nil:
		return "null"
	case string:
		return x
	case json.Number:
		return x.String()
	case bool:
		return strconv.FormatBool(x)
	}
	b, _ := json.Marshal(v)
	return string(b)
}

func blank(s string) bool { return strings.TrimSpace(s) == "" }

// str is getOptionalString: a non-blank string, else nil.
func (a args) str(name string) *string {
	if s, ok := a[name].(string); ok && !blank(s) {
		return &s
	}
	return nil
}

// required is getStringOrThrow.
func (a args) required(name string) (string, error) {
	v, ok := a[name]
	if !ok || v == nil {
		return "", missing(name)
	}
	if s, ok := v.(string); ok {
		if blank(s) {
			return "", missing(name)
		}
		return s, nil
	}
	return valueOf(v), nil
}

// integer is getOptionalInteger.
func (a args) integer(name string) (*int, error) {
	switch x := a[name].(type) {
	case string:
		if blank(x) {
			return nil, nil
		}
		n, err := strconv.ParseInt(x, 10, 32)
		if err != nil {
			return nil, invalidArg(fmt.Sprintf("For input string: \"%s\"", x))
		}
		i := int(n)
		return &i, nil
	case json.Number:
		f, err := strconv.ParseFloat(x.String(), 64)
		if err != nil || f != math.Trunc(f) || f > math.MaxInt32 || f < math.MinInt32 {
			return nil, invalidArg(name + " must be a 32-bit integer")
		}
		i := int(f)
		return &i, nil
	}
	return nil, nil
}

// double is getOptionalDouble.
func (a args) double(name string) (*float64, error) {
	var f float64
	switch x := a[name].(type) {
	case json.Number:
		v, err := strconv.ParseFloat(x.String(), 64)
		if err != nil {
			return nil, invalidArg(name + " must be a finite number")
		}
		f = v
	case string:
		if blank(x) {
			return nil, nil
		}
		v, err := strconv.ParseFloat(strings.TrimSpace(x), 64)
		if err != nil {
			return nil, invalidArg(fmt.Sprintf("For input string: \"%s\"", x))
		}
		f = v
	default:
		return nil, nil
	}
	if math.IsInf(f, 0) || math.IsNaN(f) {
		return nil, invalidArg(name + " must be a finite number")
	}
	return &f, nil
}

// boolean is getOptionalBoolean (a string counts, like Boolean.parseBoolean).
func (a args) boolean(name string) *bool {
	switch x := a[name].(type) {
	case bool:
		return &x
	case string:
		if blank(x) {
			return nil
		}
		b := strings.EqualFold(x, "true")
		return &b
	}
	return nil
}

// list is getOptionalStringList: non-blank entries, nil when none.
func (a args) list(name string) []string {
	xs, ok := a[name].([]any)
	if !ok {
		return nil
	}
	var out []string
	for _, x := range xs {
		if x == nil {
			continue
		}
		if s := valueOf(x); !blank(s) {
			out = append(out, s)
		}
	}
	return out
}

func invalidEnum(name, v string, valid []string) error {
	return invalidArg(fmt.Sprintf("Invalid %s: %s. Possible values: %s", name, v, strings.Join(valid, ", ")))
}

func oneOf(v string, valid []string) bool {
	for _, x := range valid {
		if x == v {
			return true
		}
	}
	return false
}

// enum is getOptionalEnumValue.
func (a args) enum(name string, valid []string) (*string, error) {
	var v string
	switch x := a[name].(type) {
	case nil:
		return nil, nil
	case string:
		v = x
	case []any:
		if len(x) == 0 {
			return nil, nil
		}
		v = valueOf(x[0])
	default:
		v = valueOf(x)
	}
	if blank(v) {
		return nil, nil
	}
	if !oneOf(v, valid) {
		return nil, invalidEnum(name, v, valid)
	}
	return &v, nil
}

// requiredEnum is getEnumOrThrow.
func (a args) requiredEnum(name string, valid []string) (string, error) {
	v, err := a.enum(name, valid)
	if err != nil {
		return "", err
	}
	if v == nil {
		return "", missing(name)
	}
	return *v, nil
}

// enumList is getOptionalEnumList.
func (a args) enumList(name string, valid []string) ([]string, error) {
	vs := a.list(name)
	for _, v := range vs {
		if !oneOf(v, valid) {
			return nil, invalidEnum(name, v, valid)
		}
	}
	return vs, nil
}

// branchPR reads branch/pullRequest and rejects both together.
func (a args) branchPR() (branch, pr *string, err error) {
	branch, pr = a.str("branch"), a.str("pullRequest")
	if branch != nil && pr != nil {
		return nil, nil, failure("Cannot use 'branch' and 'pullRequest' together. Use 'branch' for branch-based analysis (see list_branches) " +
			"or 'pullRequest' for pull request analysis (see list_pull_requests).")
	}
	return branch, pr, nil
}

// jdouble marshals like Java's Double.toString in Jackson output: 100.0, 85.7.
type jdouble float64

func (d jdouble) MarshalJSON() ([]byte, error) {
	f := float64(d)
	if a := math.Abs(f); a != 0 && (a >= 1e7 || a < 1e-3) {
		// Java switches to scientific notation here: 1.0E7, 1.0E-4.
		s := strconv.FormatFloat(f, 'E', -1, 64)
		mant, exp, _ := strings.Cut(s, "E")
		if !strings.Contains(mant, ".") {
			mant += ".0"
		}
		exp = strings.TrimPrefix(exp, "+")
		if strings.HasPrefix(exp, "-") {
			exp = "-" + strings.TrimLeft(exp[1:], "0")
		} else {
			exp = strings.TrimLeft(exp, "0")
		}
		return []byte(mant + "E" + exp), nil
	}
	s := strconv.FormatFloat(f, 'f', -1, 64)
	if !strings.Contains(s, ".") {
		s += ".0"
	}
	return []byte(s), nil
}

func jd(f *float64) *jdouble {
	if f == nil {
		return nil
	}
	d := jdouble(*f)
	return &d
}

// flexInt decodes a JSON number or numeric string, like Gson's int adapter.
type flexInt int

func (n *flexInt) UnmarshalJSON(b []byte) error {
	s := strings.Trim(string(b), `"`)
	if s == "null" || s == "" {
		return nil
	}
	i, err := strconv.Atoi(s)
	if err != nil {
		f, ferr := strconv.ParseFloat(s, 64)
		if ferr != nil {
			return err
		}
		i = int(f)
	}
	*n = flexInt(i)
	return nil
}
