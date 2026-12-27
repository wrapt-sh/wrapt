package analytics

import (
	"context"
	"net/http"
)

type ctxKey struct{}

// Middleware reads the _hx_id cookie (the visitor id issued by the edge) and
// stores it in the request context when it is a canonical UUID. It never sets
// cookies: only issuers do (ADR-0068).
func Middleware(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if ck, err := r.Cookie(IDCookie); err == nil && isUUID(ck.Value) {
			r = r.WithContext(context.WithValue(r.Context(), ctxKey{}, ck.Value))
		}
		next.ServeHTTP(w, r)
	})
}

// AnonymousID returns the visitor id the middleware found, if any.
func AnonymousID(ctx context.Context) (string, bool) {
	id, ok := ctx.Value(ctxKey{}).(string)
	return id, ok
}
