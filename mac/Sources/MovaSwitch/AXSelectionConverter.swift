import ApplicationServices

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

	/// Learning requires an identifiable text control. Fail closed if the app cannot
	/// describe the focused control promptly, and never read any of its contents.
	static func canRecordLearningDecision(in pid: pid_t) -> Bool {
		let app = AXUIElementCreateApplication(pid)
		guard AXUIElementSetMessagingTimeout(app, 0.02) == .success,
			  let element = focusedElement(in: app),
			  AXUIElementSetMessagingTimeout(element, 0.02) == .success,
			  let role = stringAttribute(kAXRoleAttribute, from: element),
			  role == kAXTextFieldRole || role == kAXTextAreaRole else { return false }
		var subrole: CFTypeRef?
		switch AXUIElementCopyAttributeValue(element, kAXSubroleAttribute as CFString, &subrole) {
		case .success:
			guard let name = subrole as? String else { return false }
			return name != kAXSecureTextFieldSubrole
		case .attributeUnsupported, .noValue:
			return true
		default:
			return false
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
