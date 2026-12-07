package main

import (
	"fmt"
	"os"

	"example.com/glcode-sample/internal/auth"
)

func main() {
	svc := auth.NewTokenService("glcode-secret")
	token, err := svc.IssueToken("user-42")
	if err != nil {
		fmt.Fprintf(os.Stderr, "issue failed: %v\n", err)
		os.Exit(1)
	}
	userID, err := svc.VerifyToken(token)
	if err != nil {
		fmt.Fprintf(os.Stderr, "verify failed: %v\n", err)
		os.Exit(1)
	}
	fmt.Printf("authenticated user=%s token=%s\n", userID, token)
}
