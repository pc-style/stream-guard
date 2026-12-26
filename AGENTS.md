The role of this file is to describe common mistakes and confusion points that agents
might encounter as they work in this project. If you ever encounter something in the
project that surprises you, please alert the developer working with you and indicate
that this is the case in this file to help prevent future agents from having the same issue.

An enabled macOS privacy row can belong to a previous ad-hoc build. When an installed
build still gets permission prompts, remove the old PII Guard entries from Accessibility
and Screen Recording before testing the current build.

Only the macOS reader supplies `TextReader::places()` samples. For Linux window drags,
check the window bounds and vague regions in text readings. The `rough` list stays empty.
