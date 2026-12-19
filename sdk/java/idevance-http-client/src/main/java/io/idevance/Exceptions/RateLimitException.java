package io.idevance.Exceptions;

public class RateLimitException extends IdevanceHttpException {
    public RateLimitException(String message) {
        super(message, 429, null);
    }

    public RateLimitException(String message, String details) {
        super(message, 429, details);
    }
}
