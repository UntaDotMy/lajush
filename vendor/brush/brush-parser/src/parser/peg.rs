//! PEG-based parser implementation for shell scripts.

use crate::ast::{self, SeparatorOperator, SourceLocation, maybe_location};
use crate::error::{ParseError, begins_assignment, is_array_name, split_arithmetic};
use crate::stack::{self, Branch};
use crate::tokenizer::Token;
use crate::word;
use crate::{Kept, SourceSpan};

use super::{ParserOptions, Tokens};

peg::parser! {
    pub grammar token_parser<'a>(parser_options: &ParserOptions) for Tokens<'a> {
        pub(crate) rule program() -> ast::Program =
            linebreak() c:complete_commands() linebreak() { ast::Program { complete_commands: c, unended_here_docs: vec![] } } /
            linebreak() { ast::Program { complete_commands: vec![], unended_here_docs: vec![] } }

        /// The complete command that the tokens start with, up to the end of its line, and how
        /// many tokens it has.
        pub(crate) rule first_complete_command() -> (ast::CompleteCommand, usize) =
            c:complete_command() end:position!() (&newline() / ![_]) #{|input, _pos| input.to_end()} { (c, end) }

        rule complete_commands() -> Vec<ast::CompleteCommand> =
            c:complete_command() ++ newline_list()

        rule complete_command() -> ast::CompleteCommand =
            first:and_or() remainder:(s:separator_op() l:and_or() { (s, l) })* last_sep:separator_op()? {
                let mut and_ors = vec![first];
                let mut seps = Vec::with_capacity(remainder.len());

                for (sep, ao) in remainder {
                    seps.push(sep);
                    and_ors.push(ao);
                }

                // N.B. We default to synchronous if no separator op is given.
                seps.push(last_sep.unwrap_or(SeparatorOperator::Sequence));

                let items = and_ors.into_iter().enumerate().map(|(i, ao)| ast::CompoundListItem(ao, seps[i].clone())).collect();

                ast::CompoundList(items)
            }

        rule and_or() -> ast::AndOrList =
            first:pipeline() additional:_and_or_item()* { ast::AndOrList { first, additional } }

        rule _and_or_item() -> ast::AndOr =
            op:_and_or_op() linebreak() p:pipeline() { op(p) }

        rule _and_or_op() -> fn(ast::Pipeline) -> ast::AndOr =
            specific_operator("&&") { ast::AndOr::And } /
            specific_operator("||") { ast::AndOr::Or }

        // As in bash, `!` and `time` can stand in front of a pipeline in any number and order. Without
        // one, they can only stand at the end of a line, or before a `;`.
        rule pipeline() -> ast::Pipeline =
            before:pipeline_prefix()* seq:pipe_sequence() end:(&pipeline_end())? {?
                if seq.is_empty() && (before.is_empty() || end.is_none()) {
                    Err("command")
                } else {
                    let bang = before.iter().filter(|prefix| prefix.is_none()).count() % 2 == 1;
                    let timed = before.into_iter().flatten().reduce(|timed, next| {
                        if timed.is_posix_output() { timed } else { next }
                    });
                    Ok(ast::Pipeline { timed, bang, seq, kept: Kept::default() })
                }
            }

        rule pipeline_prefix() -> Option<ast::PipelineTimed> =
            timed:pipeline_timed() { Some(timed) } /
            specific_word("!") { None }

        rule pipeline_end() -> () = quiet! {
            specific_operator(";") {} /
            newline() /
            ![_]
        }

        rule pipeline_timed() -> ast::PipelineTimed =
            non_posix_extensions_enabled() s:specific_word("time") posix_output:specific_word("-p")? end:specific_word("--")? {
                // As in bash, `--` alone has the times written as `-p` does.
                let start = s.location();
                if let Some(end) = end.or(posix_output) {
                    ast::PipelineTimed::TimedWithPosixOutput(SourceSpan::within(start, end.location()))
                } else {
                    ast::PipelineTimed::Timed(start.to_owned())
                }
            }

        pub(crate) rule pipe_sequence() -> Vec<ast::Command> =
            c:(c:command() r:&pipe_extension_redirection()? {? // check for `|&` without consuming the stream.
                let mut c = c;
                if r.is_some() {
                    add_pipe_extension_redirection(&mut c);
                }
                Ok(c)
            }) ** (pipe_operator() linebreak()) {
                c
            }

        rule pipe_operator() =
            specific_operator("|") /
            pipe_extension_redirection()

        rule pipe_extension_redirection() -> &'input Token  =
            non_posix_extensions_enabled() p:specific_operator("|&") { p }

        // N.B. We needed to move the function definition branch up to avoid conflicts with array assignment syntax.
        rule command() -> ast::Command =
            f:function_definition() { ast::Command::Function(f) } /
            c:simple_command() { ast::Command::Simple(c) } /
            c:compound_command() r:redirect_list()? { ast::Command::Compound(c, r) } /
            expected!("command")

        // N.B. The arithmetic command is a non-sh extension.
        // N.B. The arithmetic for clause command is a non-sh extension.
        // N.B. The extended test command is a non-sh extension.
        // N.B. The select command is a non-sh extension.
        pub(crate) rule compound_command() -> ast::CompoundCommand =
            non_posix_extensions_enabled() a:arithmetic_command() { ast::CompoundCommand::Arithmetic(a) } /
            non_posix_extensions_enabled() c:coproc_clause() { ast::CompoundCommand::Coprocess(c) } /
            b:brace_group() { ast::CompoundCommand::BraceGroup(b) } /
            s:subshell() { ast::CompoundCommand::Subshell(s) } /
            f:for_clause("for") { ast::CompoundCommand::ForClause(f) } /
            c:case_clause() { ast::CompoundCommand::CaseClause(c) } /
            i:if_clause() { ast::CompoundCommand::IfClause(i) } /
            w:while_clause() { ast::CompoundCommand::WhileClause(w) } /
            u:until_clause() { ast::CompoundCommand::UntilClause(u) } /
            non_posix_extensions_enabled() s:for_clause("select") { ast::CompoundCommand::SelectClause(ast::SelectClauseCommand(s)) } /
            non_posix_extensions_enabled() c:arithmetic_for_clause() { ast::CompoundCommand::ArithmeticForClause(c) } /
            non_posix_extensions_enabled() c:extended_test_command() { ast::CompoundCommand::ExtendedTest(c) } /
            expected!("compound command")

        pub(crate) rule arithmetic_command() -> ast::ArithmeticCommand =
            // N.B. If it isn't one, what's wrong is what's wrong with the nested subshells then.
            quiet! { start:touching_operators("(", "(") expr:arithmetic_expression() end:touching_operators(")", ")") {
                let loc = SourceSpan::within(
                    start.0.location(),
                    end.1.location()
                );
                ast::ArithmeticCommand { expr, loc }
            } }

        // As in bash, `((` and `))` only form an arithmetic command when each pair of
        // parentheses touch. Otherwise (e.g., `( (cmd) )`) we decline before reading any further,
        // and the text is read as nested subshells instead.
        rule touching_operators(first: &str, second: &str) -> (&'input Token, &'input Token) =
            quiet! { a:specific_operator(first) b:specific_operator(second) {?
                if locations_are_contiguous(a.location(), b.location()) {
                    Ok((a, b))
                } else {
                    Err("touching operators")
                }
            } }

        /// What stands between `((` and `))`, which the tokenizer returns as one word.
        rule arithmetic_expression() -> ast::UnexpandedArithmeticExpr =
            text:[Token::Word(..)]? {
                let value = text.map_or_else(String::new, |text| text.to_str().to_owned());
                ast::UnexpandedArithmeticExpr { value }
            }

        /// Goes down one more level; see `stack::reading`.
        rule level() = #{|_input, pos| {
            if stack::may_nest() {
                peg::RuleResult::Matched(pos, ())
            } else {
                peg::RuleResult::Failed
            }
        }}

        rule subshell() -> ast::SubshellCommand =
            start:specific_operator("(") list:compound_list() end:specific_operator(")") {
                let loc = SourceSpan::within(start.location(), end.location());
                ast::SubshellCommand { list, loc }
            }

        rule compound_list() -> ast::CompoundList =
            level() linebreak() first:and_or() remainder:(s:separator() l:and_or() { (s, l) })* last_sep:separator()? {
                let mut and_ors = vec![first];
                let mut seps = Vec::with_capacity(remainder.len());

                for (sep, ao) in remainder {
                    seps.push(sep.unwrap_or(SeparatorOperator::Sequence));
                    and_ors.push(ao);
                }

                // N.B. We default to synchronous if no separator op is given.
                let last_sep = last_sep.unwrap_or(None);
                seps.push(last_sep.unwrap_or(SeparatorOperator::Sequence));

                let items = and_ors.into_iter().enumerate().map(|(i, ao)| ast::CompoundListItem(ao, seps[i].clone())).collect();

                ast::CompoundList(items)
            }

        rule for_clause(keyword: &'static str) -> ast::ForClauseCommand =
            s:specific_word(keyword) n:name() linebreak() _in() w:wordlist()? sequential_sep() d:loop_body() {
                let start = s.location();
                let end = &d.loc;
                let loc = SourceSpan::within(start, end);
                ast::ForClauseCommand { variable_name: n.to_owned(), values: Some(w.unwrap_or_default()), body: d, loc }
            } /
            s:specific_word(keyword) n:name() d:(d:do_group() { d } / sequential_sep() d:loop_body() { d }) {
                let start = s.location();
                let end = &d.loc;
                let loc = SourceSpan::within(start, end);
                ast::ForClauseCommand { variable_name: n.to_owned(), values: None, body: d, loc }
            }

        // N.B. The arithmetic for loop is a non-sh extension.
        rule arithmetic_for_clause() -> ast::ArithmeticForClauseCommand =
            s:specific_word("for")
            touching_operators("(", "(")
            header:arithmetic_expression()
            touching_operators(")", ")")
            parts:({? <[&str; 3]>::try_from(split_arithmetic(&header.value)).or(Err("three expressions")) })
            body:arithmetic_for_body() {
                let start = s.location();
                let end = &body.loc;
                let loc = SourceSpan::within(start, end);
                let [initializer, condition, updater] = parts.map(|part| {
                    Some(ast::UnexpandedArithmeticExpr { value: part.trim_start().to_owned() })
                });
                ast::ArithmeticForClauseCommand { initializer, condition, updater, body, loc, kept: Kept::default() }
            }

        rule arithmetic_for_body() -> ast::DoGroupCommand =
            sequential_sep()? body:do_group() { body } /
            sequential_sep()? body:brace_group() { ast::DoGroupCommand { list: body.list, loc: body.loc } }

        // As in bash, a loop's body may stand in braces.
        rule loop_body() -> ast::DoGroupCommand =
            body:do_group() { body } /
            non_posix_extensions_enabled() body:brace_group() { ast::DoGroupCommand { list: body.list, loc: body.loc } }

        rule extended_test_command() -> ast::ExtendedTestExprCommand =
            s:specific_word("[[") linebreak() expr:extended_test_expression() e:specific_word("]]") {
                let start = s.location();
                let end = e.location();
                let loc = SourceSpan::within(start, end);

                ast::ExtendedTestExprCommand { expr, loc }
            }

        // N.B. The placement of linebreak() here matches bash's handling of newlines
        // within `[[ ]]` conditionals. Newlines are consumed (1) at the start of every
        // term (after `[[`, `(`, `&&`, `||`, `!`), and (2) trailing after a *complete*
        // binary test, unary-predicate test, or parenthesized expression -- but never
        // after a bare-word string test (e.g. `[[ x \n ]]` is a syntax error in bash).
        rule extended_test_expression() -> ast::ExtendedTestExpr = precedence! {
            left:(@) specific_operator("||") linebreak() right:@ { ast::ExtendedTestExpr::Or(Branch::new(left), Branch::new(right)) }
            --
            left:(@) specific_operator("&&") linebreak() right:@ { ast::ExtendedTestExpr::And(Branch::new(left), Branch::new(right)) }
            --
            e:extended_test_term() { e }
        }

        rule extended_test_term() -> ast::ExtendedTestExpr =
            specific_word("!") level() linebreak() e:extended_test_term() { ast::ExtendedTestExpr::Not(Branch::new(e)) } /
            specific_operator("(") level() linebreak() e:extended_test_expression() specific_operator(")") linebreak() { ast::ExtendedTestExpr::Parenthesized(Branch::new(e)) } /
            !specific_word("!") !extended_unary_predicate() e:extended_test_binary_predicate() linebreak() { e } /
            p:extended_unary_predicate() f:test_word() linebreak() { ast::ExtendedTestExpr::UnaryTest(p, ast::Word::from(f)) } /
            !specific_word("!") !extended_unary_predicate() w:test_word() { ast::ExtendedTestExpr::UnaryTest(ast::UnaryPredicate::StringHasNonZeroLength, ast::Word::from(w)) }

        // An unquoted unary operator (e.g. `-z`) at the start of a test is always read as that
        // operator, never as the left side of a binary test or as a bare string; this is why the
        // binary and bare-word alternatives above are guarded. The operator takes the next word
        // as its operand, even when that word looks like an operator itself (`[[ -z == ]]` tests
        // the string "=="). Only the closing `]]` and operator tokens (`&&`, `)`, `<`, ...) can't
        // be the operand; in those cases, the expression is a syntax error.
        rule test_word() -> &'input Token =
            !specific_word("]]") w:word() { w }

        rule extended_test_binary_predicate() -> ast::ExtendedTestExpr =
            // Arithmetic operators
            left:test_word() specific_word("-eq") right:test_word() { ast::ExtendedTestExpr::BinaryTest(ast::BinaryPredicate::ArithmeticEqualTo, ast::Word::from(left), ast::Word::from(right)) } /
            left:test_word() specific_word("-ne") right:test_word() { ast::ExtendedTestExpr::BinaryTest(ast::BinaryPredicate::ArithmeticNotEqualTo, ast::Word::from(left), ast::Word::from(right)) } /
            left:test_word() specific_word("-lt") right:test_word() { ast::ExtendedTestExpr::BinaryTest(ast::BinaryPredicate::ArithmeticLessThan, ast::Word::from(left), ast::Word::from(right)) } /
            left:test_word() specific_word("-le") right:test_word() { ast::ExtendedTestExpr::BinaryTest(ast::BinaryPredicate::ArithmeticLessThanOrEqualTo, ast::Word::from(left), ast::Word::from(right)) } /
            left:test_word() specific_word("-gt") right:test_word() { ast::ExtendedTestExpr::BinaryTest(ast::BinaryPredicate::ArithmeticGreaterThan, ast::Word::from(left), ast::Word::from(right)) } /
            left:test_word() specific_word("-ge") right:test_word() { ast::ExtendedTestExpr::BinaryTest(ast::BinaryPredicate::ArithmeticGreaterThanOrEqualTo, ast::Word::from(left), ast::Word::from(right)) } /
            // Non-arithmetic binary operators
            left:test_word() specific_word("-ef") right:test_word() { ast::ExtendedTestExpr::BinaryTest(ast::BinaryPredicate::FilesReferToSameDeviceAndInodeNumbers, ast::Word::from(left), ast::Word::from(right)) } /
            left:test_word() specific_word("-nt") right:test_word() { ast::ExtendedTestExpr::BinaryTest(ast::BinaryPredicate::LeftFileIsNewerOrExistsWhenRightDoesNot, ast::Word::from(left), ast::Word::from(right)) } /
            left:test_word() specific_word("-ot") right:test_word() { ast::ExtendedTestExpr::BinaryTest(ast::BinaryPredicate::LeftFileIsOlderOrDoesNotExistWhenRightDoes, ast::Word::from(left), ast::Word::from(right)) } /
            left:test_word() specific_word("==") right:test_word()  { ast::ExtendedTestExpr::BinaryTest(ast::BinaryPredicate::StringExactlyMatchesPattern, ast::Word::from(left), ast::Word::from(right)) } /
            left:test_word() specific_word("=") right:test_word()  { ast::ExtendedTestExpr::BinaryTest(ast::BinaryPredicate::StringExactlyMatchesPatternWrittenShort, ast::Word::from(left), ast::Word::from(right)) } /
            left:test_word() specific_word("!=") right:test_word()  { ast::ExtendedTestExpr::BinaryTest(ast::BinaryPredicate::StringDoesNotExactlyMatchPattern, ast::Word::from(left), ast::Word::from(right)) } /
            left:test_word() specific_word("=~") right:test_word()  { ast::ExtendedTestExpr::BinaryTest(ast::BinaryPredicate::StringMatchesRegex, ast::Word::from(left), ast::Word::from(right)) } /
            left:test_word() specific_operator("<") right:test_word()   { ast::ExtendedTestExpr::BinaryTest(ast::BinaryPredicate::LeftSortsBeforeRight, ast::Word::from(left), ast::Word::from(right)) } /
            left:test_word() specific_operator(">") right:test_word()   { ast::ExtendedTestExpr::BinaryTest(ast::BinaryPredicate::LeftSortsAfterRight, ast::Word::from(left), ast::Word::from(right)) }

        rule extended_unary_predicate() -> ast::UnaryPredicate =
            specific_word("-a") { ast::UnaryPredicate::FileExistsWrittenA } /
            specific_word("-b") { ast::UnaryPredicate::FileExistsAndIsBlockSpecialFile } /
            specific_word("-c") { ast::UnaryPredicate::FileExistsAndIsCharSpecialFile } /
            specific_word("-d") { ast::UnaryPredicate::FileExistsAndIsDir } /
            specific_word("-e") { ast::UnaryPredicate::FileExists } /
            specific_word("-f") { ast::UnaryPredicate::FileExistsAndIsRegularFile } /
            specific_word("-g") { ast::UnaryPredicate::FileExistsAndIsSetgid } /
            specific_word("-h") { ast::UnaryPredicate::FileExistsAndIsSymlink } /
            specific_word("-k") { ast::UnaryPredicate::FileExistsAndHasStickyBit } /
            specific_word("-n") { ast::UnaryPredicate::StringHasNonZeroLength } /
            specific_word("-o") { ast::UnaryPredicate::ShellOptionEnabled } /
            specific_word("-p") { ast::UnaryPredicate::FileExistsAndIsFifo } /
            specific_word("-r") { ast::UnaryPredicate::FileExistsAndIsReadable } /
            specific_word("-s") { ast::UnaryPredicate::FileExistsAndIsNotZeroLength } /
            specific_word("-t") { ast::UnaryPredicate::FdIsOpenTerminal } /
            specific_word("-u") { ast::UnaryPredicate::FileExistsAndIsSetuid } /
            specific_word("-v") { ast::UnaryPredicate::ShellVariableIsSetAndAssigned } /
            specific_word("-w") { ast::UnaryPredicate::FileExistsAndIsWritable } /
            specific_word("-x") { ast::UnaryPredicate::FileExistsAndIsExecutable } /
            specific_word("-z") { ast::UnaryPredicate::StringHasZeroLength } /
            specific_word("-G") { ast::UnaryPredicate::FileExistsAndOwnedByEffectiveGroupId } /
            specific_word("-L") { ast::UnaryPredicate::FileExistsAndIsSymlinkWrittenL } /
            specific_word("-N") { ast::UnaryPredicate::FileExistsAndModifiedSinceLastRead } /
            specific_word("-O") { ast::UnaryPredicate::FileExistsAndOwnedByEffectiveUserId } /
            specific_word("-R") { ast::UnaryPredicate::ShellVariableIsSetAndNameRef } /
            specific_word("-S") { ast::UnaryPredicate::FileExistsAndIsSocket }

        rule name() -> &'input str =
            w:[Token::Word(_, _)] { w.to_str() }

        rule _in() -> () =
            specific_word("in") { }

        rule wordlist() -> Vec<ast::Word> =
            (w:word() { ast::Word::from(w) })+

        pub(crate) rule case_clause() -> ast::CaseClauseCommand =
            start:specific_word("case") w:word() linebreak() _in() linebreak() cases:case_item()* end:specific_word("esac") {
                let loc = SourceSpan::within(start.location(), end.location());
                ast::CaseClauseCommand { value: ast::Word::from(w), cases, loc, kept: Kept::default() }
            }

        // What ends an item is looked at once its commands are read, which are read once:
        // reading them for an item with `;;` and again for one without would take twice the time
        // at each level of `case` within `case`.
        rule case_item() -> ast::CaseItem =
            open:case_item_opening() patterns:pattern() close:specific_operator(")") linebreak() cmd:compound_list()? end:case_item_end() {
                let start = open.map(Token::location).or_else(|| patterns.first().and_then(|w| w.loc.as_ref()));
                let (post_action, end) = end;
                let of_commands = cmd.as_ref().and_then(SourceLocation::location);
                let end = end.or(of_commands.as_ref()).unwrap_or_else(|| close.location());
                let loc = maybe_location(start, Some(end));
                ast::CaseItem { patterns, cmd, post_action, loc }
            }

        // As in bash, `esac` is only a pattern behind a `(`; it otherwise ends the command, so
        // the `)` in `(case a in a) ;; esac)` is the subshell's.
        rule case_item_opening() -> Option<&'input Token> =
            open:specific_operator("(") { Some(open) } /
            !specific_word("esac") { None }

        rule case_item_end() -> (ast::CaseItemPostAction, Option<&'input SourceSpan>) =
            end:case_item_post_action() linebreak() { (end.0, Some(end.1)) } /
            &specific_word("esac") { (ast::CaseItemPostAction::ExitCase, None) }

        rule case_item_post_action() -> (ast::CaseItemPostAction, &'input SourceSpan)  =
            s:specific_operator(";;") {
                (ast::CaseItemPostAction::ExitCase, s.location())
            } /
            non_posix_extensions_enabled() s:specific_operator(";;&") {
                (ast::CaseItemPostAction::ContinueEvaluatingCases, s.location())
            } /
            non_posix_extensions_enabled() s:specific_operator(";&") {
                (ast::CaseItemPostAction::UnconditionallyExecuteNextCaseItem, s.location())
            }

        rule pattern() -> Vec<ast::Word> =
            (w:word() { ast::Word::from(w) }) ++ specific_operator("|")

        rule if_clause() -> ast::IfClauseCommand =
            s:specific_word("if") condition:compound_list() specific_word("then") then:compound_list() elses:else_part()? e:specific_word("fi") {
                let start = s.location();
                let end = e.location();
                let loc = SourceSpan::within(start, end);

                ast::IfClauseCommand {
                    condition,
                    then,
                    elses,
                    loc
                }
            }

        rule else_part() -> Vec<ast::ElseClause> =
            cs:_conditional_else_part()+ u:_unconditional_else_part()? {
                let mut parts = Vec::with_capacity(cs.len() + 1);
                parts.extend(cs);

                if let Some(uncond) = u {
                    parts.push(uncond);
                }

                parts
            } /
            e:_unconditional_else_part() { vec![e] }

        rule _conditional_else_part() -> ast::ElseClause =
            specific_word("elif") condition:compound_list() specific_word("then") body:compound_list() {
                ast::ElseClause { condition: Some(condition), body }
            }

        rule _unconditional_else_part() -> ast::ElseClause =
            specific_word("else") body:compound_list() {
                ast::ElseClause { condition: None, body }
             }

        rule while_clause() -> ast::WhileOrUntilClauseCommand =
            s:specific_word("while") c:compound_list() d:do_group() {
                let start = s.location();
                let end = &d.loc;
                let loc = SourceSpan::within(start, end);

                ast::WhileOrUntilClauseCommand(c, d, loc)
            }

        rule until_clause() -> ast::WhileOrUntilClauseCommand =
            s:specific_word("until") c:compound_list() d:do_group() {
                let start = s.location();
                let end = &d.loc;
                let loc = SourceSpan::within(start, end);

                ast::WhileOrUntilClauseCommand(c, d, loc)
            }

        // N.B. Coproc is a bash extension.
        rule coproc_clause() -> ast::CoprocessCommand =
            s:specific_word("coproc") level() name:coproc_name()? body:command() {
                let start = s.location();
                let loc = body.location().unwrap_or_else(|| start.clone());

                ast::CoprocessCommand { name, body: Box::new(body), loc: SourceSpan::within(start, &loc) }
            }

        // N.B. The name must be followed by a compound command start ({ or ()
        rule coproc_name() -> ast::Word =
            w:fname() &(specific_word("{") / specific_operator("(")) {
                w
            }

        // N.B. Non-sh extensions allows use of the 'function' word to indicate a function definition.
        // N.B. Without the 'function' keyword, reserved words cannot be used as function names
        // (bash rejects e.g. `for (){ :; }`). With the 'function' keyword, reserved words are
        // allowed as function names (bash accepts e.g. `function for { :; }`).
        rule function_definition() -> ast::FunctionDefinition =
            specific_word("function") fname:fname() body:function_parens_and_body() {
                ast::FunctionDefinition { fname, body }
            } /
            fname:non_reserved_fname() body:function_parens_and_body() {
                ast::FunctionDefinition { fname, body }
            } /
            specific_word("function") fname:fname() linebreak() body:function_body() {
                ast::FunctionDefinition { fname, body }
            } /
            expected!("function definition")

        pub(crate) rule function_parens_and_body() -> ast::FunctionBody =
            specific_operator("(") specific_operator(")") linebreak() body:function_body() { body }

        // N.B. A function body must be a compound command per POSIX grammar.
        rule function_body() -> ast::FunctionBody =
            c:compound_command() r:redirect_list()? { ast::FunctionBody(c, r) }

        rule fname() -> ast::Word =
            // Special-case: don't allow it to end with an equals sign, to avoid the challenge of
            // misinterpreting certain declaration assignments as function definitions.
            // TODO(parser): Find a way to make this still work without requiring this targeted exception.
            w:[Token::Word(word, l) if !word.ends_with('=')] { ast::Word::with_location(word, l) }

        rule non_reserved_fname() -> ast::Word =
            !reserved_word() w:[Token::Word(word, l) if !begins_assignment(word)] { ast::Word::with_location(word, l) }

        rule brace_group() -> ast::BraceGroupCommand =
            start:specific_word("{") list:compound_list() end:specific_word("}") {
                let loc = SourceSpan::within(start.location(), end.location());
                ast::BraceGroupCommand { list, loc }
            }

        rule do_group() -> ast::DoGroupCommand =
            start:specific_word("do") list:compound_list() end:specific_word("done") {
                let loc = SourceSpan::within(start.location(), end.location());
                ast::DoGroupCommand { list, loc }
            }

        rule simple_command() -> ast::SimpleCommand =
            prefix:cmd_prefix() word_and_suffix:(word_or_name:cmd_word() suffix:cmd_suffix(word_or_name)? { (word_or_name, suffix) })? {
                match word_and_suffix {
                    Some((word_or_name, suffix)) => {
                        ast::SimpleCommand { prefix: Some(prefix), word_or_name: Some(ast::Word::from(word_or_name)), suffix }
                    }
                    None => {
                        ast::SimpleCommand { prefix: Some(prefix), word_or_name: None, suffix: None }
                    }
                }
            } /
            word_or_name:cmd_name() suffix:cmd_suffix(word_or_name)? {
                ast::SimpleCommand { prefix: None, word_or_name: Some(ast::Word::from(word_or_name)), suffix } } /
            expected!("simple command")

        rule cmd_name() -> &'input Token =
            non_reserved_word()

        rule cmd_word() -> &'input Token =
            !assignment_word() w:non_reserved_word() { w }

        rule cmd_prefix() -> ast::CommandPrefix =
            p:(
                i:io_redirect() { ast::CommandPrefixOrSuffixItem::IoRedirect(i) } /
                assignment_and_word:assignment_word() {
                    let (assignment, word) = assignment_and_word;
                    ast::CommandPrefixOrSuffixItem::AssignmentWord(assignment, word)
                }
            )+ { ast::CommandPrefix(p) }

        // As in bash, an array can only be an argument of what assigns variables, and there only
        // before any redirection.
        rule cmd_suffix(name: &Token) -> ast::CommandSuffix =
            takes_arrays(name) first:(array_argument() / plain_argument())+ rest:argument()* {
                let mut items = first;
                items.extend(rest);
                ast::CommandSuffix(items)
            } /
            s:argument()+ { ast::CommandSuffix(s) }

        rule takes_arrays(name: &Token) =
            quiet! { &[_] {?
                let takes_arrays = matches!(
                    name.to_str(),
                    "alias" | "declare" | "eval" | "export" | "let" | "local" | "readonly" | "typeset"
                );
                if takes_arrays { Ok(()) } else { Err("array") }
            } }

        rule array_argument() -> ast::CommandPrefixOrSuffixItem =
            a:array_assignment() { ast::CommandPrefixOrSuffixItem::AssignmentWord(a.0, a.1) }

        rule argument() -> ast::CommandPrefixOrSuffixItem =
            i:io_redirect() { ast::CommandPrefixOrSuffixItem::IoRedirect(i) } /
            word_argument()

        rule plain_argument() -> ast::CommandPrefixOrSuffixItem =
            !io_redirect() a:word_argument() { a }

        rule word_argument() -> ast::CommandPrefixOrSuffixItem =
            a:scalar_assignment() { ast::CommandPrefixOrSuffixItem::AssignmentWord(a.0, a.1) } /
            w:word() { ast::CommandPrefixOrSuffixItem::Word(ast::Word::from(w)) }

        rule redirect_list() -> ast::RedirectList =
            r:io_redirect()+ { ast::RedirectList(r) } /
            expected!("redirect list")

        // N.B. Named descriptors are extensions to the POSIX standard.
        rule io_redirect() -> ast::IoRedirect =
            non_posix_extensions_enabled() v:io_variable() r:numbered_io_redirect() {
                ast::IoRedirect::Assigned(v, Box::new(r))
            } /
            numbered_io_redirect()

        // N.B. here strings are extensions to the POSIX standard.
        rule numbered_io_redirect() -> ast::IoRedirect =
            n:io_number()? f:io_file() {
                    let (kind, target) = f;
                    ast::IoRedirect::File(n, kind, target)
                } /
            non_posix_extensions_enabled() specific_operator("&>>") target:filename() { ast::IoRedirect::OutputAndError(ast::Word::from(target), true) } /
            non_posix_extensions_enabled() specific_operator("&>") target:filename() { ast::IoRedirect::OutputAndError(ast::Word::from(target), false) } /
            non_posix_extensions_enabled() n:io_number()? specific_operator("<<<") w:word() { ast::IoRedirect::HereString(n, ast::Word::from(w)) } /
            n:io_number()? h:io_here() { ast::IoRedirect::HereDocument(n, h) } /
            expected!("I/O redirect")

        rule io_file() -> (ast::IoFileRedirectKind, ast::IoFileRedirectTarget) =
            specific_operator("<")  f:io_filename() { (ast::IoFileRedirectKind::Read, f) } /
            specific_operator("<&") f:io_fd_duplication_source() { (ast::IoFileRedirectKind::DuplicateInput, f) } /
            specific_operator(">")  f:io_filename() { (ast::IoFileRedirectKind::Write, f) } /
            specific_operator(">&") f:io_fd_duplication_source() { (ast::IoFileRedirectKind::DuplicateOutput, f) } /
            specific_operator(">>") f:io_filename() { (ast::IoFileRedirectKind::Append, f) } /
            specific_operator("<>") f:io_filename() { (ast::IoFileRedirectKind::ReadAndWrite, f) } /
            specific_operator(">|") f:io_filename() { (ast::IoFileRedirectKind::Clobber, f) }

        rule io_fd_duplication_source() -> ast::IoFileRedirectTarget =
            w:word() { ast::IoFileRedirectTarget::Duplicate(ast::Word::from(w)) }

        rule io_fd() -> u32 =
            w:[Token::Word(_, _)] {? w.to_str().parse().or(Err("io_fd u32")) }

        rule io_filename() -> ast::IoFileRedirectTarget =
            f:filename() { ast::IoFileRedirectTarget::Filename(ast::Word::from(f)) }

        rule filename() -> &'input Token =
            word()

        pub(crate) rule io_here() -> ast::IoHereDocument =
           specific_operator("<<-") here_tag:here_tag() doc:[_] closing_tag:here_tag() {
                let requires_expansion = !here_tag.to_str().contains(['\'', '"', '\\']);
                ast::IoHereDocument {
                    remove_tabs: true,
                    requires_expansion,
                    here_end: ast::Word::from(here_tag),
                    doc: ast::Word::from(doc)
                }
            } /
            specific_operator("<<") here_tag:here_tag() doc:[_] closing_tag:here_tag() {
                let requires_expansion = !here_tag.to_str().contains(['\'', '"', '\\']);
                ast::IoHereDocument {
                    remove_tabs: false,
                    requires_expansion,
                    here_end: ast::Word::from(here_tag),
                    doc: ast::Word::from(doc)
                }
            }

        rule here_tag() -> &'input Token =
            word()

        rule newline_list() -> () =
            newline()+ {}

        rule linebreak() -> () =
            quiet! {
                newline()* {}
            }

        rule separator_op() -> ast::SeparatorOperator =
            specific_operator("&") { ast::SeparatorOperator::Async } /
            specific_operator(";") { ast::SeparatorOperator::Sequence }

        rule separator() -> Option<ast::SeparatorOperator> =
            s:separator_op() linebreak() { Some(s) } /
            newline_list() { None }

        rule sequential_sep() -> () =
            specific_operator(";") linebreak() /
            newline_list()

        //
        // Token interpretation
        //

        rule non_reserved_word() -> &'input Token =
            !reserved_word() w:word() { w }

        rule word() -> &'input Token =
            [Token::Word(_, _)]

        rule reserved_word() -> &'input Token =
            [Token::Word(w, _) if matches!(w.as_str(),
                "!" |
                "{" |
                "}" |
                "case" |
                "do" |
                "done" |
                "elif" |
                "else" |
                "esac" |
                "fi" |
                "for" |
                "if" |
                "in" |
                "then" |
                "until" |
                "while"
            )] /

            // N.B. bash also treats the following as reserved.
            non_posix_extensions_enabled() token:non_posix_reserved_word_token() { token }

        rule non_posix_reserved_word_token() -> &'input Token =
            specific_word("[[") /
            specific_word("]]") /
            specific_word("function") /
            specific_word("select") /
            specific_word("coproc")

        rule newline() -> () = quiet! {
            specific_operator("\n") {}
        }

        pub(crate) rule assignment_word() -> (ast::Assignment, ast::Word) =
            array_assignment() /
            scalar_assignment()

        rule array_assignment() -> (ast::Assignment, ast::Word) =
            non_posix_extensions_enabled() word:array_start() elements:array_elements() end:specific_operator(")") {?
                let (w, l) = (word.to_str(), word.location());
                let mut parsed = word::parse_array_assignment(w, elements.as_slice(), parser_options)?;

                let mut all_as_word = w.to_owned();
                all_as_word.push('(');
                for (i, e) in elements.iter().enumerate() {
                    if i > 0 {
                        all_as_word.push(' ');
                    }
                    all_as_word.push_str(e);
                }
                all_as_word.push(')');

                let loc = SourceSpan::within(l, end.location());
                parsed.loc = loc.clone();
                Ok((parsed, ast::Word::with_location(&all_as_word, &loc)))
            }

        // The name of an array and the parenthesis right behind it.
        rule array_start() -> &'input Token = quiet! {
            w:[Token::Word(word, _) if is_array_name(word)] open:specific_operator("(") {?
                if locations_are_contiguous(w.location(), open.location()) {
                    Ok(w)
                } else {
                    Err("array")
                }
            }
        }

        rule scalar_assignment() -> (ast::Assignment, ast::Word) =
            // N.B. What's wrong with a token that has been taken isn't an error at the next one.
            quiet! { [Token::Word(w, l)] {?
                let mut parsed = word::parse_scalar_assignment(w.as_str(), parser_options).map_err(|_| "not assignment word")?;
                parsed.loc = l.clone();
                Ok((parsed, ast::Word::with_location(w, l)))
            } }

        // A standalone compound assignment value, i.e. the `(...)` half of an array assignment.
        // Used to reinterpret text that only became recognizable as a compound value after
        // expansion.
        pub(crate) rule compound_assignment_value() -> Vec<&'input String> =
            non_posix_extensions_enabled() specific_operator("(") elements:array_elements() specific_operator(")") {
                elements
            }

        rule array_elements() -> Vec<&'input String> =
             linebreak() e:array_element()* { e }

        rule array_element() -> &'input String =
            linebreak() [Token::Word(e, _)] linebreak() { e }

        // N.B. An I/O number must be a string of only digits, and it must be
        // followed by a '<' or '>' character (but not consume them). We also
        // need to make sure that there was no space between the number and the
        // redirection operator; unfortunately we don't have the space anymore
        // but we can infer it by looking at the tokens' locations.
        rule io_variable() -> ast::AssignmentName =
            [Token::Word(w, var_loc) if w.starts_with('{')]
            &([Token::Operator(o, redir_loc) if
                    o.starts_with(['<', '>']) &&
                    locations_are_contiguous(var_loc, redir_loc)]) {?
                word::parse_redirection_variable(w, parser_options).ok_or("io variable")
            }

        rule io_number() -> ast::IoFd =
            [Token::Word(w, num_loc) if w.chars().all(|c: char| c.is_ascii_digit())]
            &([Token::Operator(o, redir_loc) if
                    o.starts_with(['<', '>']) &&
                    locations_are_contiguous(num_loc, redir_loc)]) {?

                // A run of ASCII digits still need not fit in an `IoFd`; e.g.
                // `echo 99999999999999999999>&1` overflows. Decline the rule
                // instead of unwrapping, so the token is reconsidered as an
                // ordinary word rather than panicking the parser.
                w.parse().map_err(|_| "io number out of range")
            }

        //
        // Helpers
        //
        rule specific_operator(expected: &str) -> &'input Token =
            [Token::Operator(w, _) if w.as_str() == expected]

        rule specific_word(expected: &str) -> &'input Token =
            [Token::Word(w, _) if w.as_str() == expected]

        rule non_posix_extensions_enabled() -> () =
            &[_] {? if !parser_options.sh_mode { Ok(()) } else { Err("posix") } }
    }
}

// add `2>&1` to the command if the pipeline is `|&`
fn add_pipe_extension_redirection(c: &mut ast::Command) {
    fn add_to_redirect_list(l: &mut Option<ast::RedirectList>, r: ast::IoRedirect) {
        if let Some(l) = l {
            l.0.push(r);
        } else {
            let v = vec![r];
            *l = Some(ast::RedirectList(v));
        }
    }

    let r = ast::IoRedirect::File(
        Some(2),
        ast::IoFileRedirectKind::DuplicateOutput,
        ast::IoFileRedirectTarget::Fd(1),
    );

    match c {
        ast::Command::Simple(c) => {
            let r = ast::CommandPrefixOrSuffixItem::IoRedirect(r);
            if let Some(l) = &mut c.suffix {
                l.0.push(r);
            } else {
                c.suffix = Some(ast::CommandSuffix(vec![r]));
            }
        }
        ast::Command::Compound(_, l) => add_to_redirect_list(l, r),
        ast::Command::Function(f) => add_to_redirect_list(&mut f.body.1, r),
    }
}

#[inline]
fn locations_are_contiguous(loc_left: &crate::SourceSpan, loc_right: &crate::SourceSpan) -> bool {
    loc_left.end.byte_offset == loc_right.start.byte_offset
}

impl peg::Parse for Tokens<'_> {
    type PositionRepr = usize;

    #[inline]
    fn start(&self) -> usize {
        0
    }

    #[inline]
    fn is_eof(&self, p: usize) -> bool {
        p >= self.tokens.len()
    }

    #[inline]
    fn position_repr(&self, p: usize) -> Self::PositionRepr {
        p
    }
}

impl Tokens<'_> {
    /// Reads the tokens with the grammar, which has room on the stack for all that nests in them.
    ///
    /// # Arguments
    ///
    /// * `grammar` - Reads them.
    pub(crate) fn read<T>(grammar: impl Fn() -> T) -> Result<T, ParseError> {
        stack::reading(grammar).ok_or(ParseError::TooDeep)
    }

    /// Matches all the tokens there are.
    const fn to_end(&self) -> peg::RuleResult<()> {
        peg::RuleResult::Matched(self.tokens.len(), ())
    }
}

impl<'a> peg::ParseElem<'a> for Tokens<'a> {
    type Element = &'a Token;

    #[inline]
    fn parse_elem(&'a self, pos: usize) -> peg::RuleResult<Self::Element> {
        match self.tokens.get(pos) {
            Some(c) => peg::RuleResult::Matched(pos + 1, c),
            None => peg::RuleResult::Failed,
        }
    }
}
