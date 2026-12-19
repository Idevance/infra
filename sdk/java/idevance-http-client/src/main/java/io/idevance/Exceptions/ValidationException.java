package io.idevance.Exceptions;

public class ValidationException extends IdevanceHttpException {
    public ValidationException(String message) {
        super(message, 400, null);
    }

    public ValidationException(String message, int statusCode, String details) {
        super(message, statusCode, details);
    }
}
