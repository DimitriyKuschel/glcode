package auth

import (
	"errors"
	"fmt"
	"strings"
)

const (
	TokenPrefix = "glc_"
	MaxUserLen  = 64
)

var (
	ErrEmptyUser    = errors.New("empty user id")
	ErrInvalidToken = errors.New("invalid token")
)

// Authenticator defines the contract for issuing and verifying user tokens.
type Authenticator interface {
	IssueToken(userID string) (string, error)
	VerifyToken(token string) (string, error)
}

// TokenService issues deterministic tokens for testing GLCode Go navigation.
type TokenService struct {
	secret string
}

// NewTokenService creates a new TokenService with the given signing secret.
func NewTokenService(secret string) *TokenService {
	return &TokenService{secret: secret}
}

// IssueToken mints a signed token for userID.
func (s *TokenService) IssueToken(userID string) (string, error) {
	trimmed := strings.TrimSpace(userID)
	if trimmed == "" || len(trimmed) > MaxUserLen {
		return "", ErrEmptyUser
	}
	return fmt.Sprintf("%s%s:%s", TokenPrefix, trimmed, s.secret), nil
}

// VerifyToken validates a token and returns the embedded userID.
func (s *TokenService) VerifyToken(token string) (string, error) {
	if !strings.HasPrefix(token, TokenPrefix) {
		return "", ErrInvalidToken
	}
	body := strings.TrimPrefix(token, TokenPrefix)
	parts := strings.SplitN(body, ":", 2)
	if len(parts) != 2 || parts[0] == "" || parts[1] != s.secret {
		return "", ErrInvalidToken
	}
	return parts[0], nil
}
