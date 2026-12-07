package auth

import "testing"

func TestTokenService_IssueAndVerify(t *testing.T) {
	svc := NewTokenService("s3cr3t")

	tests := []struct {
		name      string
		userID    string
		wantError bool
	}{
		{name: "valid user", userID: "alice", wantError: false},
		{name: "trimmed user", userID: "  bob  ", wantError: false},
		{name: "empty user", userID: "", wantError: true},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			tok, err := svc.IssueToken(tc.userID)
			if tc.wantError {
				if err == nil {
					t.Fatalf("expected error for %q, got token %q", tc.userID, tok)
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected error: %v", err)
			}
			got, err := svc.VerifyToken(tok)
			if err != nil {
				t.Fatalf("verify failed: %v", err)
			}
			if got == "" {
				t.Fatalf("expected non-empty user id")
			}
		})
	}
}

func TestTokenService_VerifyInvalid(t *testing.T) {
	svc := NewTokenService("s3cr3t")

	t.Run("missing prefix", func(t *testing.T) {
		if _, err := svc.VerifyToken("alice:s3cr3t"); err == nil {
			t.Fatal("expected error for missing prefix")
		}
	})

	t.Run("wrong secret", func(t *testing.T) {
		if _, err := svc.VerifyToken("glc_alice:wrong"); err == nil {
			t.Fatal("expected error for wrong secret")
		}
	})
}

func BenchmarkIssueToken(b *testing.B) {
	svc := NewTokenService("bench")
	for i := 0; i < b.N; i++ {
		_, _ = svc.IssueToken("bench-user")
	}
}
