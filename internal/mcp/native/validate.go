package native

import (
	"bytes"
	"encoding/json"
	"fmt"
	"sort"
	"strings"
)

// schema is the subset of JSON Schema the upstream tool definitions use.
type schema struct {
	Type                 string             `json:"type"`
	Enum                 []string           `json:"enum"`
	Items                *schema            `json:"items"`
	Properties           map[string]*schema `json:"properties"`
	Required             []string           `json:"required"`
	AdditionalProperties *bool              `json:"additionalProperties"`
}

// validationError is upstream's answer when the MCP SDK rejects the
// arguments against the tool's inputSchema, before the tool runs.
func validationError(tool string, errs []string) string {
	return fmt.Sprintf("Tool (%s) input validation failed: Validation failed: JSON schema validation errors: [%s]", tool, strings.Join(errs, ", "))
}

// validate checks arguments like the SDK's validator (networknt) and words
// the errors the same: properties in name order (enum before type), then
// undeclared properties in argument order, then missing required ones.
func (s *schema) validate(raw json.RawMessage) []string {
	var errs []string
	keys, vals := objectFields(raw)
	names := make([]string, 0, len(s.Properties))
	for n := range s.Properties {
		names = append(names, n)
	}
	sort.Strings(names)
	for _, n := range names {
		if v, ok := vals[n]; ok {
			errs = append(errs, s.Properties[n].check("/"+n, v)...)
		}
	}
	if s.AdditionalProperties != nil && !*s.AdditionalProperties {
		for _, k := range keys {
			if _, ok := s.Properties[k]; !ok {
				errs = append(errs, fmt.Sprintf(": property '%s' is not defined in the schema and the schema does not allow additional properties", k))
			}
		}
	}
	for _, r := range s.Required {
		if _, ok := vals[r]; !ok {
			errs = append(errs, fmt.Sprintf(": required property '%s' not found", r))
		}
	}
	return errs
}

func (s *schema) check(at string, v json.RawMessage) []string {
	var errs []string
	found := jsonType(v)
	if len(s.Enum) > 0 {
		var str string
		if found != "string" || json.Unmarshal(v, &str) != nil || !oneOf(str, s.Enum) {
			quoted := make([]string, len(s.Enum))
			for i, e := range s.Enum {
				quoted[i] = `"` + e + `"`
			}
			errs = append(errs, fmt.Sprintf("%s: does not have a value in the enumeration [%s]", at, strings.Join(quoted, ", ")))
		}
	}
	if s.Items != nil && found == "array" {
		var items []json.RawMessage
		_ = json.Unmarshal(v, &items)
		for i, it := range items {
			errs = append(errs, s.Items.check(fmt.Sprintf("%s/%d", at, i), it)...)
		}
	}
	if s.Type != "" && found != s.Type && !(s.Type == "number" && found == "integer") {
		errs = append(errs, fmt.Sprintf("%s: %s found, %s expected", at, found, s.Type))
	}
	return errs
}

// jsonType names a JSON value's type the way the validator does.
func jsonType(v json.RawMessage) string {
	v = bytes.TrimSpace(v)
	if len(v) == 0 {
		return "null"
	}
	switch v[0] {
	case 'n':
		return "null"
	case 't', 'f':
		return "boolean"
	case '"':
		return "string"
	case '[':
		return "array"
	case '{':
		return "object"
	}
	if bytes.ContainsAny(v, ".eE") {
		return "number"
	}
	return "integer"
}

// objectFields returns an object's keys in order and their raw values; not
// an object (null, absent) is no fields.
func objectFields(raw json.RawMessage) ([]string, map[string]json.RawMessage) {
	vals := map[string]json.RawMessage{}
	dec := json.NewDecoder(bytes.NewReader(raw))
	if t, err := dec.Token(); err != nil || t != json.Delim('{') {
		return nil, vals
	}
	var keys []string
	for dec.More() {
		t, err := dec.Token()
		if err != nil {
			break
		}
		k, _ := t.(string)
		var v json.RawMessage
		if dec.Decode(&v) != nil {
			break
		}
		if _, seen := vals[k]; !seen {
			keys = append(keys, k)
		}
		vals[k] = v
	}
	return keys, vals
}
