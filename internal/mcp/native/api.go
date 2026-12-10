package native

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strconv"
	"strings"
)

// errUnauthorized is SonarQube rejecting the token: the engine answers HTTP
// 401 so the shim refreshes the token and resends the call once.
var errUnauthorized = errors.New("SonarQube answered with Not authorized. Please check server credentials.")

// apiError is a failed SonarQube Web API call, worded like the upstream
// server's ServerApiHelper.handleError so agents see the same messages.
type apiError struct {
	status int
	msg    string
	// prefixed: one of upstream's ServerApiException subclasses, whose
	// message starts with "SonarQube answered with ".
	prefixed bool
}

func (e *apiError) Error() string {
	if e.prefixed {
		return "SonarQube answered with " + e.msg
	}
	return e.msg
}

// client calls one SonarQube server's Web API with the caller's token.
type client struct {
	ctx   context.Context
	http  *http.Client
	base  string
	token string
}

// query builds a query string like upstream's UrlBuilder: parameters in
// insertion order, absent values skipped, lists comma-joined.
type query struct{ parts []string }

func (q *query) str(name string, v *string) *query {
	if v != nil {
		q.parts = append(q.parts, url.QueryEscape(name)+"="+url.QueryEscape(*v))
	}
	return q
}

func (q *query) val(name, v string) *query { return q.str(name, &v) }

func (q *query) num(name string, v *int) *query {
	if v != nil {
		q.val(name, strconv.Itoa(*v))
	}
	return q
}

func (q *query) boolean(name string, v *bool) *query {
	if v != nil {
		q.val(name, strconv.FormatBool(*v))
	}
	return q
}

func (q *query) list(name string, vs []string) *query {
	if len(vs) > 0 {
		enc := make([]string, len(vs))
		for i, v := range vs {
			enc[i] = url.QueryEscape(v)
		}
		q.parts = append(q.parts, url.QueryEscape(name)+"="+strings.Join(enc, ","))
	}
	return q
}

func (q *query) path(p string) string {
	if len(q.parts) == 0 {
		return p
	}
	return p + "?" + strings.Join(q.parts, "&")
}

func (c *client) url(path string) string {
	return strings.TrimSuffix(c.base, "/") + "/" + strings.TrimPrefix(path, "/")
}

// get fetches path (with its query) and decodes the JSON answer into out.
func (c *client) get(path string, out any) error {
	b, err := c.do(http.MethodGet, path, nil)
	if err != nil {
		return err
	}
	if out == nil {
		return nil
	}
	if err := json.Unmarshal(b, out); err != nil {
		return fmt.Errorf("unexpected answer from %s: %v", c.url(path), err)
	}
	return nil
}

// post sends a form like upstream's helper.post (body built by the caller).
func (c *client) post(path string, form *query) error {
	_, err := c.do(http.MethodPost, path, strings.NewReader(strings.Join(form.parts, "&")))
	return err
}

func (c *client) do(method, path string, body io.Reader) ([]byte, error) {
	u := c.url(path)
	req, err := http.NewRequestWithContext(c.ctx, method, u, body)
	if err != nil {
		return nil, err
	}
	if body != nil {
		req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	}
	if c.token != "" {
		req.Header.Set("Authorization", "Bearer "+c.token)
	}
	resp, err := c.http.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	b, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, err
	}
	if resp.StatusCode/100 == 2 {
		return b, nil
	}
	return nil, httpError(resp.StatusCode, u, b)
}

// httpError maps a failed answer the way upstream's handleError does.
func httpError(status int, u string, body []byte) error {
	failed := func(msg string) string {
		s := "Error " + strconv.Itoa(status) + " on " + u
		if msg != "" {
			s += ": " + msg
		}
		return s
	}
	switch {
	case status == http.StatusUnauthorized:
		return errUnauthorized
	case status == http.StatusForbidden:
		msg := jsonError(body)
		if msg == "" {
			msg = "Forbidden"
		}
		return &apiError{status: status, msg: msg, prefixed: true}
	case status == http.StatusNotFound, status >= 500:
		return &apiError{status: status, msg: failed(""), prefixed: true}
	}
	return &apiError{status: status, msg: failed(jsonError(body))}
}

// jsonError extracts SonarQube's {"errors":[{"msg":...}]} or {"message":...}.
func jsonError(body []byte) string {
	var r struct {
		Errors  []map[string]any `json:"errors"`
		Message any              `json:"message"`
	}
	if json.Unmarshal(body, &r) != nil {
		return ""
	}
	var msgs []string
	for _, e := range r.Errors {
		m, ok := e["msg"].(string)
		if !ok {
			msgs = nil
			break
		}
		msgs = append(msgs, m)
	}
	if len(msgs) > 0 {
		return strings.Join(msgs, ", ")
	}
	if m, ok := r.Message.(string); ok {
		return m
	}
	return ""
}

// formatError is upstream ToolExecutor.formatErrorMessage for an error a
// tool did not handle itself.
func formatError(err error) string {
	var ae *apiError
	switch {
	case errors.Is(err, errUnauthorized):
		return err.Error() + ". Please verify your token is valid and has the correct permissions."
	case errors.As(err, &ae) && ae.status == http.StatusForbidden:
		return err.Error() + ". Please verify your token has the required permissions for this operation."
	case errors.As(err, &ae) && ae.status == http.StatusNotFound:
		return err.Error() + ". Please verify your token is valid and the requested resource exists."
	}
	return err.Error()
}
