#![warn(missing_docs)]
#![doc = include_str!("readme.md")]

use language_highlight::HighlightResult;
use std::io::{self, BufRead, Write};

use std::{
    error::Error,
    fmt::{Display, Formatter},
};

/// Errors that can occur during REPL execution.
///
/// This enum covers I/O errors from the terminal and custom errors
/// from the language integration layer.
#[derive(Debug)]
pub enum ReplError {
    /// An I/O error occurred during terminal communication or file access.
    Io(std::io::Error),
    /// A custom error occurred within the language-specific handler.
    Other(String),
}

impl Display for ReplError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            ReplError::Io(e) => write!(f, "IO error: {}", e),
            ReplError::Other(s) => write!(f, "{}", s),
        }
    }
}

impl Error for ReplError {}

impl From<std::io::Error> for ReplError {
    fn from(e: std::io::Error) -> Self {
        ReplError::Io(e)
    }
}

impl From<String> for ReplError {
    fn from(s: String) -> Self {
        ReplError::Other(s)
    }
}

impl From<&str> for ReplError {
    fn from(s: &str) -> Self {
        ReplError::Other(s.to_string())
    }
}

/// The result of handling a line in the REPL.
///
/// This indicates whether the REPL should continue running or terminate
/// after processing the current input.
pub enum HandleResult {
    /// Continue the REPL session and wait for the next input.
    Continue,
    /// Exit the REPL session immediately.
    Exit,
}

/// Interface for language integration in the REPL.
///
/// Implement this trait to provide language-specific behavior like
/// syntax highlighting, completion checking, and code execution.
///
/// # Usage Scenario
///
/// The `ReplHandler` is used by [`Repl`] to:
/// 1. Customize the prompt based on whether it's a new command or a continuation.
/// 2. Provide syntax highlighting for the current input line.
/// 3. Determine if a multi-line input is complete and ready for execution.
/// 4. Execute the collected code and decide whether to continue the REPL loop.
///
/// # Example
///
/// ```rust
/// use language_repl::{HandleResult, ReplError, ReplHandler};
///
/// struct MyHandler;
///
/// impl ReplHandler for MyHandler {
///     fn prompt(&self, is_continuation: bool) -> &str {
///         if is_continuation { "... " } else { ">>> " }
///     }
///
///     fn is_complete(&self, code: &str) -> bool {
///         code.ends_with(';')
///     }
///
///     fn handle_line(&mut self, line: &str) -> Result<HandleResult, ReplError> {
///         println!("Executing: {}", line);
///         Ok(HandleResult::Continue)
///     }
/// }
/// ```
pub trait ReplHandler {
    /// Get syntax highlighting for the given code.
    ///
    /// Returns `None` if no highlighting should be applied.
    fn highlight<'a>(&self, _code: &'a str) -> Option<HighlightResult<'a>> {
        None
    }

    /// Returns the prompt string to display.
    ///
    /// `is_continuation` is true if the REPL is in multi-line input mode
    /// (i.e., the previous line was not complete).
    fn prompt(&self, is_continuation: bool) -> &str;

    /// Checks if the current input buffer represents a complete statement.
    ///
    /// If this returns `false`, the REPL will enter multi-line mode and
    /// allow the user to continue typing.
    fn is_complete(&self, code: &str) -> bool;

    /// Executes the given line (or multiple lines) of code.
    ///
    /// Returns a `HandleResult` indicating whether to continue or exit.
    fn handle_line(&mut self, line: &str) -> Result<HandleResult, ReplError>;

    /// Gets the current indentation level for the next line in multi-line mode.
    ///
    /// This is used for auto-indentation when the user presses Enter in
    /// the middle of a multi-line block.
    fn get_indent(&self, _code: &str) -> usize {
        // No indentation by default
        0
    }
}

/// A buffer for managing lines of text in the REPL.
///
/// `LineBuffer` handles single and multi-line input, cursor positioning,
/// and basic editing operations like insertion and backspace.
pub struct LineBuffer {
    /// The lines of text in the buffer.
    lines: Vec<String>,
    /// The index of the current line being edited.
    current_line: usize,
    /// The cursor position (character offset) within the current line.
    cursor_pos: usize,
}

impl LineBuffer {
    /// Creates a new empty `LineBuffer`.
    pub fn new() -> Self {
        Self { lines: vec![String::new()], current_line: 0, cursor_pos: 0 }
    }

    /// Inserts a character at the current cursor position.
    pub fn insert(&mut self, ch: char) {
        self.lines[self.current_line].insert(self.cursor_pos, ch);
        self.cursor_pos += 1;
    }

    /// Removes the character before the current cursor position (backspace).
    ///
    /// Returns `true` if a character or line was removed, `false` if the
    /// buffer was already at the very beginning.
    pub fn backspace(&mut self) -> bool {
        if self.cursor_pos > 0 {
            self.cursor_pos -= 1;
            self.lines[self.current_line].remove(self.cursor_pos);
            true
        }
        else if self.current_line > 0 {
            // Merge with the previous line
            let current = self.lines.remove(self.current_line);
            self.current_line -= 1;
            self.cursor_pos = self.lines[self.current_line].chars().count();
            self.lines[self.current_line].push_str(&current);
            true
        }
        else {
            false
        }
    }

    /// Returns the full text content of the buffer as a single string.
    ///
    /// Multiple lines are joined with newline characters.
    pub fn full_text(&self) -> String {
        self.lines.join("\n")
    }

    /// Clears the buffer and resets the cursor to the beginning.
    pub fn clear(&mut self) {
        self.lines = vec![String::new()];
        self.current_line = 0;
        self.cursor_pos = 0;
    }

    /// Returns `true` if the buffer is completely empty.
    pub fn is_empty(&self) -> bool {
        self.lines.len() == 1 && self.lines[0].is_empty()
    }
}

/// The main REPL engine.
///
/// `Repl` manages the terminal interface, handles user input,
/// and coordinates with a `ReplHandler` to provide language-specific
/// functionality.
///
/// # Example
///
/// ```no_run
/// use language_repl::{HandleResult, Repl, ReplError, ReplHandler};
///
/// struct MyHandler;
/// impl ReplHandler for MyHandler {
///     fn prompt(&self, _: bool) -> &str {
///         "> "
///     }
///     fn is_complete(&self, code: &str) -> bool {
///         true
///     }
///     fn handle_line(&mut self, line: &str) -> Result<HandleResult, ReplError> {
///         println!("You typed: {}", line);
///         Ok(HandleResult::Continue)
///     }
/// }
///
/// let mut repl = Repl::new(MyHandler);
/// repl.run().expect("REPL failed");
/// ```
pub struct Repl<H: ReplHandler> {
    /// The handler that implements language-specific logic.
    handler: H,
}

impl<H: ReplHandler> Repl<H> {
    /// Creates a new `Repl` with the given handler.
    pub fn new(handler: H) -> Self {
        Self { handler }
    }

    /// Runs the REPL loop.
    ///
    /// 逐行读取标准输入直到处理器返回 [`HandleResult::Exit`] 或输入结束。多行输入按
    /// [`ReplHandler::is_complete`] 累积，续行按 [`ReplHandler::get_indent`] 预置空格。
    pub fn run(&mut self) -> Result<(), ReplError> {
        let stdin = io::stdin();
        let mut input = stdin.lock();
        let mut stdout = io::stdout();
        let mut pending = String::new();
        let mut is_continuation = false;
        let mut line = String::new();

        loop {
            write!(stdout, "{}", self.handler.prompt(is_continuation))?;
            stdout.flush()?;

            line.clear();
            let bytes = input.read_line(&mut line)?;
            if bytes == 0 {
                if !pending.is_empty() {
                    match self.handler.handle_line(&pending) {
                        Ok(HandleResult::Exit) => break,
                        Ok(HandleResult::Continue) => {}
                        Err(error) => eprintln!("Error: {error}"),
                    }
                    pending.clear();
                    continue;
                }
                writeln!(stdout, "\nEOF")?;
                break;
            }

            let trimmed = line.trim_end_matches(['\r', '\n']);
            if pending.is_empty() {
                pending.push_str(trimmed);
            }
            else {
                pending.push_str(trimmed);
            }

            if self.handler.is_complete(&pending) {
                let full_code = std::mem::take(&mut pending);
                match self.handler.handle_line(&full_code) {
                    Ok(HandleResult::Exit) => break,
                    Ok(HandleResult::Continue) => {}
                    Err(error) => eprintln!("Error: {error}"),
                }
                is_continuation = false;
                continue;
            }

            is_continuation = true;
            let indent = self.handler.get_indent(&pending);
            pending.push('\n');
            for _ in 0..indent {
                pending.push(' ');
            }
        }

        Ok(())
    }
}
