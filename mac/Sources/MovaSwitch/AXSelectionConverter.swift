import ApplicationServices

struct TextCursor {
	let element: AXUIElement
	let offset: Int

	func advanced(by count: Int) -> TextCursor {
		TextCursor(element: element, offset: offset + count)
	}

	func matches(_ current: TextCursor?) -> Bool {
		guard let current else { return false }
		return offset == current.offset && CFEqual(element, current.element)
	}
}

final class AXSelectionConverter: SelectionConverting {
	private let translator: KeyboardLayoutTranslator
	private weak var inputSource: InputSourceControl?

	init(translator: KeyboardLayoutTranslator, inputSource: InputSourceControl) {
		self.translator = translator
		self.inputSource = inputSource
	}

	func convertSelection() -> RewriteAction? {
		guard let inputSource,
			  let originalLayout = inputSource.currentLayout(),
			  let element = Self.focusedElement(in: AXUIElementCreateSystemWide()),
			  Self.stringAttribute(kAXSubroleAttribute, from: element) != kAXSecureTextFieldSubrole,
			  let selected = Self.stringAttribute(kAXSelectedTextAttribute, from: element),
			  !selected.isEmpty,
			  let conversion = translator.selectionConversion(for: selected) else { return nil }

		var settable = DarwinBoolean(false)
		guard AXUIElementIsAttributeSettable(element, kAXSelectedTextAttribute as CFString, &settable) == .success,
			  settable.boolValue else {
			return nil
		}
		guard inputSource.select(conversion.target), inputSource.currentLayout() == conversion.target else {
			_ = inputSource.select(originalLayout)
			return nil
		}

		guard AXUIElementSetAttributeValue(
			element,
			kAXSelectedTextAttribute as CFString,
			conversion.replacement as CFString
		) == .success else {
			_ = inputSource.select(originalLayout)
			return nil
		}

		return RewriteAction(
			span: .selection,
			deleteCount: selected.count,
			insertText: conversion.replacement,
			switchTo: conversion.target
		)
	}

	static func canRecordLearningDecision(in pid: pid_t) -> Bool {
		focusedTextControl(in: pid) != nil
	}

	/// Only read the caret position. A selection or inaccessible field closes the window.
	static func caret(in pid: pid_t) -> TextCursor? {
		guard let element = focusedTextControl(in: pid) else { return nil }
		var value: CFTypeRef?
		guard AXUIElementCopyAttributeValue(element, kAXSelectedTextRangeAttribute as CFString, &value) == .success,
			  let value, CFGetTypeID(value) == AXValueGetTypeID() else { return nil }
		let rangeValue = (value as! AXValue)
		var range = CFRange(location: 0, length: 0)
		guard AXValueGetValue(rangeValue, .cfRange, &range), range.length == 0,
			  (0...(Int.max - 64)).contains(range.location) else { return nil }
		return TextCursor(element: element, offset: range.location)
	}

	private static func focusedTextControl(in pid: pid_t) -> AXUIElement? {
		let app = AXUIElementCreateApplication(pid)
		guard AXUIElementSetMessagingTimeout(app, 0.02) == .success,
			  let element = focusedElement(in: app),
			  AXUIElementSetMessagingTimeout(element, 0.02) == .success,
			  let role = stringAttribute(kAXRoleAttribute, from: element),
			  role == kAXTextFieldRole || role == kAXTextAreaRole else { return nil }
		var subrole: CFTypeRef?
		switch AXUIElementCopyAttributeValue(element, kAXSubroleAttribute as CFString, &subrole) {
		case .success:
			guard let name = subrole as? String, name != kAXSecureTextFieldSubrole else { return nil }
			return element
		case .attributeUnsupported, .noValue:
			return element
		default:
			return nil
		}
	}

	private static func focusedElement(in app: AXUIElement) -> AXUIElement? {
		var value: CFTypeRef?
		guard AXUIElementCopyAttributeValue(
			app,
			kAXFocusedUIElementAttribute as CFString,
			&value
		) == .success, let value, CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
		return value as! AXUIElement
	}

	private static func stringAttribute(_ attribute: String, from element: AXUIElement) -> String? {
		var value: CFTypeRef?
		guard AXUIElementCopyAttributeValue(element, attribute as CFString, &value) == .success else { return nil }
		return value as? String
	}
}
