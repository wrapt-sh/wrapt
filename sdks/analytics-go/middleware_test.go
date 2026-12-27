package analytics

import (
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestMiddlewareReadsHxID(t *testing.T) {
	const id = "0194c0de-0000-7000-8000-0000000000aa"
	cases := []struct {
		name   string
		cookie *http.Cookie
		want   string
		ok     bool
	}{
		{"valid", &http.Cookie{Name: "_hx_id", Value: id}, id, true},
		{"uppercase", &http.Cookie{Name: "_hx_id", Value: "0194C0DE-0000-7000-8000-0000000000AA"}, "0194C0DE-0000-7000-8000-0000000000AA", true},
		{"not a uuid", &http.Cookie{Name: "_hx_id", Value: "hello"}, "", false},
		{"braced uuid", &http.Cookie{Name: "_hx_id", Value: "{" + id + "}"}, "", false},
		{"urn uuid", &http.Cookie{Name: "_hx_id", Value: "urn:uuid:" + id}, "", false},
		{"other cookie", &http.Cookie{Name: "sid", Value: id}, "", false},
		{"absent", nil, "", false},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			var got string
			var ok bool
			h := Middleware(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				got, ok = AnonymousID(r.Context())
			}))
			req := httptest.NewRequest("GET", "/", nil)
			if c.cookie != nil {
				req.AddCookie(c.cookie)
			}
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)
			if got != c.want || ok != c.ok {
				t.Fatalf("got (%q,%v), want (%q,%v)", got, ok, c.want, c.ok)
			}
			if len(rec.Result().Cookies()) != 0 || rec.Header().Get("Set-Cookie") != "" {
				t.Fatal("middleware must never set cookies")
			}
		})
	}
}
