package dev.i234.rabbithole;

import android.content.Context;
import android.text.Editable;
import android.text.Selection;
import android.view.KeyEvent;
import android.view.View;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.ExtractedText;
import android.view.inputmethod.ExtractedTextRequest;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;

/**
 * What the on-screen keyboard writes in. It keeps a copy of the text around
 * the caret for the keyboard to read; every edit goes to the native side,
 * which answers with the text the field really has. Nothing here is logged.
 */
final class TextInputView extends View {
    // `ImeEdit` on the native side.
    private static final int COMPOSE = 0, COMMIT = 1, FINISH = 2, RECOMPOSE = 3, DELETE = 4, SELECT = 5, NEXT = 6;

    private final InputMethodManager keyboard;
    private final Editable text = Editable.Factory.getInstance().newEditable("");
    private long session;
    private int kind, options;
    private boolean secret;
    /** Edits sent in this session. */
    private int sent;

    TextInputView(Context context) {
        super(context);
        keyboard = (InputMethodManager) context.getSystemService(Context.INPUT_METHOD_SERVICE);
        setFocusable(true);
        setFocusableInTouchMode(true);
        if (android.os.Build.VERSION.SDK_INT >= 26) {
            setDefaultFocusHighlightEnabled(false);
            setImportantForAutofill(IMPORTANT_FOR_AUTOFILL_NO);
        }
    }

    void start(long session, int kind, int options, String before, String selected, String after) {
        this.session = session;
        this.kind = kind;
        this.options = options;
        int variation = kind & (EditorInfo.TYPE_MASK_CLASS | EditorInfo.TYPE_MASK_VARIATION);
        secret = variation == (EditorInfo.TYPE_CLASS_TEXT | EditorInfo.TYPE_TEXT_VARIATION_WEB_PASSWORD);
        sent = 0;
        put(before, selected, after);
        requestFocus();
        keyboard.restartInput(this);
    }

    void stop() {
        if (session == 0) return;
        session = 0;
        put("", "", "");
        keyboard.restartInput(this);
    }

    /** The field as it is after the edit `n`. */
    void now(long session, int n, String before, String selected, String after, boolean fromStart, boolean toEnd, boolean composing) {
        if (session != this.session || n != sent || secret) return;
        int a = Selection.getSelectionStart(text), b = Selection.getSelectionEnd(text);
        String all = text.toString();
        String left = all.substring(0, Math.min(a, b)), right = all.substring(Math.max(a, b));
        boolean composed = BaseInputConnection.getComposingSpanStart(text) >= 0;
        boolean known = all.substring(Math.min(a, b), Math.max(a, b)).equals(selected)
                && (fromStart ? left.equals(before) : left.endsWith(before))
                && (toEnd ? right.equals(after) : right.startsWith(after));
        if (known && (composing || !composed)) return;
        put(before, selected, after);
        // The keyboard forgets the word it was composing: the field did.
        if (composed) keyboard.restartInput(this);
        else tell();
    }

    void show(boolean on) {
        if (on) {
            requestFocus();
            keyboard.showSoftInput(this, 0);
        } else if (getWindowToken() != null) {
            keyboard.hideSoftInputFromWindow(getWindowToken(), 0);
        }
    }

    private void put(String before, String selected, String after) {
        BaseInputConnection.removeComposingSpans(text);
        text.replace(0, text.length(), before + selected + after);
        Selection.setSelection(text, before.length(), before.length() + selected.length());
    }

    private void tell() {
        keyboard.updateSelection(this, Selection.getSelectionStart(text), Selection.getSelectionEnd(text),
                BaseInputConnection.getComposingSpanStart(text), BaseInputConnection.getComposingSpanEnd(text));
    }

    @Override
    public boolean onCheckIsTextEditor() {
        return session != 0;
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo info) {
        if (session == 0) return null;
        info.inputType = kind;
        info.imeOptions = options;
        info.initialSelStart = Selection.getSelectionStart(text);
        info.initialSelEnd = Selection.getSelectionEnd(text);
        Connection connection = new Connection(session);
        info.initialCapsMode = connection.getCursorCapsMode(kind);
        return connection;
    }

    private final class Connection extends BaseInputConnection {
        private final long own;
        private int batch;

        Connection(long session) {
            super(TextInputView.this, true);
            own = session;
        }

        @Override
        public Editable getEditable() {
            return text;
        }

        /** Many keyboards learn where the caret is from this. */
        @Override
        public ExtractedText getExtractedText(ExtractedTextRequest request, int flags) {
            if (!live()) return null;
            ExtractedText all = new ExtractedText();
            all.text = text.toString();
            all.partialStartOffset = -1;
            all.partialEndOffset = -1;
            all.selectionStart = Selection.getSelectionStart(text);
            all.selectionEnd = Selection.getSelectionEnd(text);
            all.flags = (kind & EditorInfo.TYPE_TEXT_FLAG_MULTI_LINE) == 0 ? ExtractedText.FLAG_SINGLE_LINE : 0;
            return all;
        }

        private boolean live() {
            return own == session;
        }

        private void send(int what, String words, int a, int b) {
            MainActivity.imeEdit(own, ++sent, what, words, a, b);
        }

        private int from() {
            return Math.min(Selection.getSelectionStart(text), Selection.getSelectionEnd(text));
        }

        private boolean done() {
            if (batch == 0) tell();
            return true;
        }

        @Override
        public boolean beginBatchEdit() {
            batch++;
            return live();
        }

        @Override
        public boolean endBatchEdit() {
            if (batch > 0 && --batch == 0 && live()) tell();
            return batch > 0;
        }

        @Override
        public boolean setComposingText(CharSequence words, int caret) {
            if (!live()) return false;
            send(COMPOSE, words.toString(), caret, 0);
            super.setComposingText(words, caret);
            return done();
        }

        @Override
        public boolean commitText(CharSequence words, int caret) {
            if (!live()) return false;
            if ("\n".contentEquals(words)) {
                key(KeyEvent.KEYCODE_ENTER);
                return true;
            }
            send(COMMIT, words.toString(), caret, 0);
            super.commitText(words, caret);
            if (secret) text.clear();
            return done();
        }

        @Override
        public boolean finishComposingText() {
            if (!live()) return false;
            if (getComposingSpanStart(text) >= 0) send(FINISH, "", 0, 0);
            super.finishComposingText();
            if (secret) text.clear();
            return done();
        }

        @Override
        public boolean setComposingRegion(int start, int end) {
            if (!live()) return false;
            send(RECOMPOSE, "", clamp(start) - from(), clamp(end) - from());
            super.setComposingRegion(start, end);
            return done();
        }

        @Override
        public boolean deleteSurroundingText(int before, int after) {
            if (!live()) return false;
            send(DELETE, "", Math.max(before, 0), Math.max(after, 0));
            super.deleteSurroundingText(before, after);
            return done();
        }

        @Override
        public boolean deleteSurroundingTextInCodePoints(int before, int after) {
            int a = from(), b = Math.max(Selection.getSelectionStart(text), Selection.getSelectionEnd(text));
            int left = Math.min(before, Character.codePointCount(text, 0, a));
            int right = Math.min(after, Character.codePointCount(text, b, text.length()));
            return deleteSurroundingText(before == left ? a - Character.offsetByCodePoints(text, a, -left) : before,
                    after == right ? Character.offsetByCodePoints(text, b, right) - b : after);
        }

        @Override
        public boolean setSelection(int start, int end) {
            if (!live()) return false;
            if (start < 0 || end < 0 || start > text.length() || end > text.length()) return true;
            send(SELECT, "", start - from(), end - from());
            super.setSelection(start, end);
            return done();
        }

        @Override
        public boolean performEditorAction(int action) {
            if (!live()) return false;
            if (action == EditorInfo.IME_ACTION_NEXT) send(NEXT, "", 0, 0);
            else key(KeyEvent.KEYCODE_ENTER);
            return true;
        }

        @Override
        public boolean sendKeyEvent(KeyEvent event) {
            if (!live()) return false;
            int code = event.getKeyCode();
            if (code == KeyEvent.KEYCODE_DEL || code == KeyEvent.KEYCODE_FORWARD_DEL || code == KeyEvent.KEYCODE_ENTER || moves(code)) {
                if (event.getAction() != KeyEvent.ACTION_MULTIPLE) {
                    MainActivity.imeKey(own, code, event.getMetaState(), event.getAction() == KeyEvent.ACTION_DOWN);
                }
                return true;
            }
            int letter = event.getUnicodeChar();
            if (letter > ' ' || code == KeyEvent.KEYCODE_SPACE) {
                if (event.getAction() == KeyEvent.ACTION_DOWN) commitText(new String(Character.toChars(Math.max(letter, ' '))), 1);
                return true;
            }
            return super.sendKeyEvent(event);
        }

        /** The keys (and the gestures) of a keyboard that move the caret. */
        private boolean moves(int code) {
            switch (code) {
                case KeyEvent.KEYCODE_DPAD_UP:
                case KeyEvent.KEYCODE_DPAD_DOWN:
                case KeyEvent.KEYCODE_DPAD_LEFT:
                case KeyEvent.KEYCODE_DPAD_RIGHT:
                case KeyEvent.KEYCODE_MOVE_HOME:
                case KeyEvent.KEYCODE_MOVE_END:
                case KeyEvent.KEYCODE_PAGE_UP:
                case KeyEvent.KEYCODE_PAGE_DOWN:
                    return true;
                default:
                    return false;
            }
        }

        private void key(int code) {
            MainActivity.imeKey(own, code, 0, true);
            MainActivity.imeKey(own, code, 0, false);
        }

        private int clamp(int at) {
            return Math.max(0, Math.min(at, text.length()));
        }
    }
}
