package io.idevance.Exceptions;

public class AuthException extends IdevanceHttpException {
    public AuthException(String message) {
        super(message, 401, null);
    }

    public AuthException(String message, int statusCode, String details) {
        super(message, statusCode, details);
    }
}
